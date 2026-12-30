use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::Handler;

pub const MAX_INFLIGHT: usize = 32;

struct InflightGuard(Arc<AtomicUsize>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ============================ Unix (AF_UNIX socket) ============================

#[cfg(unix)]
mod imp {
    use super::{Handler, InflightGuard, MAX_INFLIGHT};
    use crate::hook_ipc::framing;
    use std::fs;
    use std::io::{self, BufReader};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};

    pub struct HookServer {
        socket_path: PathBuf,
        /// `(dev, ino)` do arquivo de socket que ESTE servidor criou: o
        /// `stop` só apaga o path enquanto ele ainda for este arquivo.
        socket_id: Option<(u64, u64)>,
        shutdown: Arc<AtomicBool>,
        /// Ponta que acorda a accept-thread: soltá-la é o aviso de parada.
        wake: Option<UnixStream>,
        accept_handle: Option<JoinHandle<()>>,
        /// Só de teste: o `stop` avisa que entrou e espera a liberação
        /// (ver [`HookServer::hold_shutdown`]).
        #[cfg(test)]
        hold:
            std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    }

    /// `accept` que o `stop` acorda sem depender do path do socket.
    ///
    /// O aviso antigo era um `UnixStream::connect(socket_path)`, e o
    /// `accept()` bloqueante só acordava se essa conexão chegasse NESTE
    /// listener. Bastava ela falhar (arquivo de socket apagado, fds
    /// esgotados) ou cair no listener de outro servidor que religou no mesmo
    /// path para a accept-thread dormir para sempre — e o `join()` do `stop`
    /// com ela. Aqui a thread espera no `poll` o listener E a ponta de um
    /// par de sockets que só o `stop` fecha: acordar não abre fd nem passa
    /// pelo sistema de arquivos, então não tem como falhar nem errar de dono.
    struct Incoming {
        listener: UnixListener,
        wake: UnixStream,
    }

    impl Iterator for Incoming {
        type Item = io::Result<UnixStream>;

        fn next(&mut self) -> Option<Self::Item> {
            loop {
                let mut fds = [
                    libc::pollfd {
                        fd: self.listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: self.wake.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: `fds` é um array válido de 2 `pollfd` vivo durante
                // a chamada, e os dois fds pertencem a `self`.
                let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Some(Err(err));
                }
                if fds[1].revents != 0 {
                    return None;
                }
                // O listener é não-bloqueante: se o cliente desistiu entre o
                // `poll` e o `accept`, volta para o `poll` em vez de dormir
                // num `accept` que o `stop` não alcança.
                match self.listener.accept() {
                    Ok((stream, _)) => return Some(stream.set_nonblocking(false).map(|()| stream)),
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(err) => return Some(Err(err)),
                }
            }
        }
    }

    impl HookServer {
        pub fn bind(socket_path: &Path, handler: Handler) -> std::io::Result<HookServer> {
            if socket_path.exists() {
                let _ = fs::remove_file(socket_path);
            }
            let listener = UnixListener::bind(socket_path)?;
            listener.set_nonblocking(true)?;
            let socket_id = socket_id(socket_path);
            let (wake, wake_rx) = UnixStream::pair()?;
            let shutdown = Arc::new(AtomicBool::new(false));

            let accept_shutdown = shutdown.clone();
            let inflight = Arc::new(AtomicUsize::new(0));
            let accept_handle = thread::spawn(move || {
                let incoming = Incoming {
                    listener,
                    wake: wake_rx,
                };
                crate::accept_loop::serve(incoming, &accept_shutdown, |stream| {
                    dispatch(stream, &handler, &inflight)
                });
            });

            Ok(HookServer {
                socket_path: socket_path.to_path_buf(),
                socket_id,
                shutdown,
                wake: Some(wake),
                accept_handle: Some(accept_handle),
                #[cfg(test)]
                hold: std::sync::Mutex::new(None),
            })
        }

        /// Só de teste: segura o `shutdown()` deste servidor. Devolve o
        /// canal que avisa quando o `stop` entrou e o que o libera; soltar o
        /// segundo sem mandar nada também libera, então nenhuma thread fica
        /// presa se o teste falhar no meio.
        #[cfg(test)]
        pub(crate) fn hold_shutdown(
            &mut self,
        ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            *self.hold.lock().unwrap() = Some((entered_tx, release_rx));
            (entered_rx, release_tx)
        }

        pub fn shutdown(mut self) {
            self.stop();
        }

        fn stop(&mut self) {
            #[cfg(test)]
            if let Some((entered, release)) = self.hold.lock().unwrap().take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            self.shutdown.store(true, Ordering::SeqCst);
            // Apaga o arquivo de socket só se ele ainda for o deste servidor:
            // outro servidor que religou no mesmo path fica com o arquivo
            // dele (antes isso nunca era alcançado — o `join` travava). A
            // conferência vem com o listener ainda aberto, para o inode
            // comparado ser o de um socket vivo, e só na primeira chamada
            // (o `take`): o `shutdown()` passa aqui de novo pelo `Drop`, já
            // com o listener solto e o inode livre para ser de outro.
            if let Some(id) = self.socket_id.take() {
                if socket_id(&self.socket_path) == Some(id) {
                    let _ = fs::remove_file(&self.socket_path);
                }
            }
            drop(self.wake.take());
            if let Some(handle) = self.accept_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for HookServer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn socket_id(path: &Path) -> Option<(u64, u64)> {
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.dev(), meta.ino()))
    }

    fn dispatch(stream: UnixStream, handler: &Handler, inflight: &Arc<AtomicUsize>) {
        let handler = handler.clone();
        let inflight = inflight.clone();
        if inflight.fetch_add(1, Ordering::SeqCst) >= MAX_INFLIGHT {
            let guard = InflightGuard(inflight);
            thread::spawn(move || {
                let _guard = guard;
                framing::reject_overloaded(stream);
            });
            return;
        }
        thread::spawn(move || {
            let _guard = InflightGuard(inflight);
            serve(stream, handler);
        });
    }

    fn serve(stream: UnixStream, handler: Handler) {
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        framing::serve_connection(BufReader::new(read_half), stream, &handler);
    }
}

// ============================ Windows (named pipe) ============================

#[cfg(windows)]
mod imp {
    use super::{Handler, InflightGuard, MAX_INFLIGHT};
    use crate::hook_ipc::framing;
    use crate::hook_ipc::pipe;
    use std::io::BufReader;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};

    pub struct HookServer {
        name: Vec<u16>,
        shutdown: Arc<AtomicBool>,
        accept_handle: Option<JoinHandle<()>>,
    }

    impl HookServer {
        pub fn bind(socket_path: &Path, handler: Handler) -> std::io::Result<HookServer> {
            let name = pipe::pipe_name(socket_path);
            let shutdown = Arc::new(AtomicBool::new(false));

            let accept_name = name.clone();
            let accept_shutdown = shutdown.clone();
            let inflight = Arc::new(AtomicUsize::new(0));
            let accept_handle = thread::spawn(move || loop {
                if accept_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let instance = pipe::create_instance(&accept_name);
                if instance == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                    break;
                }
                let connected = pipe::wait_connect(instance);
                if accept_shutdown.load(Ordering::SeqCst) {
                    pipe::close(instance);
                    break;
                }
                if !connected {
                    pipe::close(instance);
                    continue;
                }
                dispatch(pipe::into_file(instance), &handler, &inflight);
            });

            Ok(HookServer {
                name,
                shutdown,
                accept_handle: Some(accept_handle),
            })
        }

        pub fn shutdown(mut self) {
            self.stop();
        }

        fn stop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            // desbloqueia o ConnectNamedPipe pendente conectando um cliente efêmero
            let _ = pipe::connect(&self.name);
            if let Some(handle) = self.accept_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for HookServer {
        fn drop(&mut self) {
            self.stop();
        }
    }

    fn dispatch(stream: pipe::Pipe, handler: &Handler, inflight: &Arc<AtomicUsize>) {
        let handler = handler.clone();
        let inflight = inflight.clone();
        if inflight.fetch_add(1, Ordering::SeqCst) >= MAX_INFLIGHT {
            let guard = InflightGuard(inflight);
            thread::spawn(move || {
                let _guard = guard;
                framing::reject_overloaded(stream);
            });
            return;
        }
        thread::spawn(move || {
            let _guard = InflightGuard(inflight);
            serve(stream, handler);
        });
    }

    fn serve(stream: pipe::Pipe, handler: Handler) {
        let Ok(read_half) = stream.try_clone() else {
            return;
        };
        framing::serve_connection(BufReader::new(read_half), stream, &handler);
    }
}

pub use imp::HookServer;
