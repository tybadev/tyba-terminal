//! O que o ⌘V / Ctrl+V cola num painel: arquivos, texto ou imagem.
//!
//! Com só uma imagem na área de transferência (print, imagem copiada do
//! navegador) não há texto para colar, e o paste morria vazio — nada chegava
//! ao PTY. Arrastar a mesma imagem funcionava porque o drop cola o CAMINHO do
//! arquivo, e o Claude Code e o Codex anexam a imagem de um caminho colado.
//! Aqui a imagem vira um PNG num diretório temporário do TYBA e o paste segue
//! o caminho do drop: o painel recebe o caminho, sem Enter.
//!
//! Arquivos copiados no gerenciador de arquivos (⌘C no Finder, Ctrl+C no
//! Explorer, no Nautilus ou no Dolphin) colam os caminhos, igual a arrastá-los.
//!
//! Ordem: lista de arquivos, depois texto, depois imagem. A lista ganha do
//! texto porque o Finder põe também o NOME do arquivo como texto; texto
//! copiado de um editor não traz lista nenhuma e segue texto.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

/// A resposta do core ao webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ClipboardPaste {
    Files { paths: Vec<String> },
    Text { text: String },
    Image { path: String },
    Empty,
}

/// A imagem crua da área de transferência: RGBA de 8 bits por canal.
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A regra de decisão. A imagem só é lida (e gravada) quando não há texto:
/// ler e codificar um print grande custa, e o caso comum é texto.
pub fn decide(
    files: Vec<PathBuf>,
    text: Option<String>,
    image: impl FnOnce() -> Option<Result<String, String>>,
) -> Result<ClipboardPaste, String> {
    let paths = local_paths(files);
    if !paths.is_empty() {
        return Ok(ClipboardPaste::Files { paths });
    }
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        return Ok(ClipboardPaste::Text { text });
    }
    match image() {
        Some(path) => Ok(ClipboardPaste::Image { path: path? }),
        None => Ok(ClipboardPaste::Empty),
    }
}

/// Só caminhos locais absolutos. O `arboard` já decodifica o percent-encoding
/// do `text/uri-list` do Linux e descarta o que não é `file://`, mas só corta
/// o prefixo `file://`: sobra o `\r` do fim de linha CRLF (que a RFC 2483
/// manda) e o host de `file://host/...`. `localhost` é local; outro host vira
/// caminho relativo e fica de fora. Caminho fora de UTF-8 também fica: o
/// webview só recebe texto.
fn local_paths(files: Vec<PathBuf>) -> Vec<String> {
    files
        .iter()
        .filter_map(|p| p.to_str())
        .map(|p| p.strip_suffix('\r').unwrap_or(p))
        .map(|p| match p.strip_prefix("localhost/") {
            Some(rest) => format!("/{rest}"),
            None => p.to_owned(),
        })
        .filter(|p| Path::new(p).is_absolute())
        .collect()
}

/// Onde os PNGs colados ficam: `<cache do app>/paste`. O cache é do usuário
/// nos três SO; o `/tmp` do Linux é compartilhado, e lá outro usuário poderia
/// criar o diretório antes e ler os prints.
pub fn paste_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_cache_dir()
        .map(|d| d.join("paste"))
        .map_err(|e| format!("achar o cache do app: {e}"))
}

/// Grava a imagem como PNG em `dir` (criado se faltar, `0700` no unix) e
/// devolve o caminho.
pub fn save_png(dir: &Path, image: &Rgba) -> Result<PathBuf, String> {
    let expected = image.width as usize * image.height as usize * 4;
    if image.width == 0 || image.height == 0 || image.data.len() != expected {
        return Err("a imagem da área de transferência está vazia ou corrompida".into());
    }
    create_private_dir(dir)?;
    let path = dir.join(format!("{}.png", uuid::Uuid::new_v4()));
    let file = std::fs::File::create(&path).map_err(|e| format!("gravar a imagem: {e}"))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), image.width, image.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    let mut w = enc
        .write_header()
        .map_err(|e| format!("gravar a imagem: {e}"))?;
    w.write_image_data(&image.data)
        .map_err(|e| format!("gravar a imagem: {e}"))?;
    w.finish().map_err(|e| format!("gravar a imagem: {e}"))?;
    Ok(path)
}

/// Quanto um PNG colado vive antes da limpeza da abertura: o agente já leu o
/// caminho há muito tempo, e sem isto o cache só cresce.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Apaga os `*.png` comuns direto em `dir` com mtime mais velho que `max_age`.
/// Não segue symlink nem desce em subpasta; o resto fica. Erro em qualquer
/// passo só pula o arquivo: limpeza nunca derruba nada.
pub fn sweep_old(dir: &Path, now: SystemTime, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // `file_type` do `DirEntry` não segue symlink.
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        let path = entry.path();
        if !is_file || path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let old = std::fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("criar {}: {e}", dir.display()))?;
    // `mode` só vale na criação: uma pasta que já existia com outro modo
    // (versão antiga, `umask`) ficaria aberta. Aperta para 0700 e recusa
    // symlink ou pasta de outro usuário.
    #[cfg(unix)]
    crate::session::verify_private_dir(dir).map_err(|e| format!("pasta {}: {e}", dir.display()))?;
    Ok(())
}

/// Lê a área de transferência do sistema e decide. Bloqueia (codificar o
/// PNG): chamar fora da main thread.
pub fn read(app: &AppHandle) -> Result<ClipboardPaste, String> {
    let clipboard = app.clipboard();
    // O plugin não expõe a lista de arquivos; o `arboard` dele, sim.
    let files = arboard::Clipboard::new()
        .and_then(|mut c| c.get().file_list())
        .unwrap_or_default();
    decide(files, clipboard.read_text().ok(), || {
        let image = clipboard.read_image().ok()?;
        let rgba = Rgba {
            width: image.width(),
            height: image.height(),
            data: image.rgba().to_vec(),
        };
        let saved = paste_dir(app).and_then(|dir| save_png(&dir, &rgba));
        Some(saved.map(|p| p.to_string_lossy().into_owned()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel() -> Rgba {
        Rgba {
            width: 1,
            height: 1,
            data: vec![255, 0, 0, 255],
        }
    }

    #[test]
    fn text_wins_and_the_image_is_never_read() {
        let got = decide(Vec::new(), Some("git status".into()), || {
            panic!("a imagem não deveria ser lida com texto presente")
        });
        assert_eq!(
            got,
            Ok(ClipboardPaste::Text {
                text: "git status".into()
            })
        );
    }

    #[test]
    fn image_without_text_becomes_a_path() {
        let got = decide(Vec::new(), None, || {
            Some(Ok("/tmp/tyba-paste/a.png".into()))
        });
        assert_eq!(
            got,
            Ok(ClipboardPaste::Image {
                path: "/tmp/tyba-paste/a.png".into()
            })
        );
    }

    #[test]
    fn empty_text_counts_as_no_text() {
        // O macOS devolve "" (e não erro) em alguns casos de imagem pura.
        let got = decide(Vec::new(), Some(String::new()), || {
            Some(Ok("/x.png".into()))
        });
        assert_eq!(
            got,
            Ok(ClipboardPaste::Image {
                path: "/x.png".into()
            })
        );
    }

    #[test]
    fn nothing_at_all_is_empty() {
        assert_eq!(decide(Vec::new(), None, || None), Ok(ClipboardPaste::Empty));
    }

    #[test]
    fn a_failed_save_is_an_error_not_a_silent_empty() {
        let got = decide(Vec::new(), None, || Some(Err("disco cheio".into())));
        assert_eq!(got, Err("disco cheio".into()));
    }

    #[test]
    fn serializes_with_a_kind_tag() {
        let json = serde_json::to_string(&ClipboardPaste::Image {
            path: "/a.png".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"kind":"image","path":"/a.png"}"#);
        let json = serde_json::to_string(&ClipboardPaste::Empty).unwrap();
        assert_eq!(json, r#"{"kind":"empty"}"#);
    }

    #[test]
    fn save_png_writes_a_readable_png_in_a_private_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("tyba-paste");
        let path = save_png(&dir, &pixel()).unwrap();
        assert_eq!(path.parent(), Some(dir.as_path()));
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("png"));

        let decoder =
            png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (1, 1));
        assert_eq!(&buf[..4], &[255, 0, 0, 255]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_paste_dir_that_already_existed_open_is_tightened_to_0700() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("paste");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        save_png(&dir, &pixel()).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_paste_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = tmp.path().join("paste");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(save_png(&link, &pixel()).is_err());
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
    }

    #[test]
    fn each_paste_gets_its_own_file() {
        let tmp = tempfile::tempdir().unwrap();
        let a = save_png(tmp.path(), &pixel()).unwrap();
        let b = save_png(tmp.path(), &pixel()).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn save_png_rejects_a_truncated_buffer() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = Rgba {
            width: 2,
            height: 2,
            data: vec![0; 4],
        };
        assert!(save_png(tmp.path(), &bad).is_err());
        assert!(std::fs::read_dir(tmp.path()).unwrap().next().is_none());
    }

    #[test]
    #[cfg(unix)]
    fn a_file_list_wins_over_the_name_the_finder_puts_as_text() {
        let got = decide(
            vec!["/Users/dev/My File.txt".into(), "/tmp/b.png".into()],
            Some("My File.txt".into()),
            || panic!("a imagem não deveria ser lida com arquivos presentes"),
        );
        assert_eq!(
            got,
            Ok(ClipboardPaste::Files {
                paths: vec!["/Users/dev/My File.txt".into(), "/tmp/b.png".into()]
            })
        );
    }

    #[test]
    fn plain_text_without_a_file_list_stays_text() {
        let got = decide(Vec::new(), Some("src/main.rs".into()), || None);
        assert_eq!(
            got,
            Ok(ClipboardPaste::Text {
                text: "src/main.rs".into()
            })
        );
    }

    #[test]
    #[cfg(unix)]
    fn uri_list_leftovers_become_local_paths() {
        // O que o `arboard` devolve de um `text/uri-list` CRLF já decodificado
        // (`file:///tmp/white%20space.txt`, `file://localhost/tmp/a.png`).
        let got = local_paths(vec![
            "/tmp/white space.txt\r".into(),
            "localhost/tmp/a.png\r".into(),
            "/tmp/last.txt".into(),
        ]);
        assert_eq!(
            got,
            vec!["/tmp/white space.txt", "/tmp/a.png", "/tmp/last.txt"]
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_remote_host_or_relative_path_is_refused() {
        // `file://server/share/x` vira `server/share/x` no `arboard`.
        let got = decide(
            vec!["server/share/x.txt".into(), "relative.txt".into()],
            Some("texto".into()),
            || None,
        );
        assert_eq!(
            got,
            Ok(ClipboardPaste::Text {
                text: "texto".into()
            })
        );
    }

    #[test]
    #[cfg(windows)]
    fn windows_paths_from_hdrop_pass() {
        let got = local_paths(vec![r"C:\Users\dev\a.txt".into()]);
        assert_eq!(got, vec![r"C:\Users\dev\a.txt"]);
    }

    #[test]
    fn files_serialize_with_a_kind_tag() {
        let json = serde_json::to_string(&ClipboardPaste::Files {
            paths: vec!["/a".into()],
        })
        .unwrap();
        assert_eq!(json, r#"{"kind":"files","paths":["/a"]}"#);
    }

    fn file_with_age(path: &Path, now: SystemTime, age: Duration) {
        let f = std::fs::File::create(path).unwrap();
        f.set_modified(now - age).unwrap();
    }

    #[test]
    fn sweep_removes_only_old_plain_pngs_in_the_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let now = SystemTime::now();
        let old = MAX_AGE + Duration::from_secs(60);
        let new = Duration::from_secs(60);

        file_with_age(&dir.join("old.png"), now, old);
        file_with_age(&dir.join("new.png"), now, new);
        file_with_age(&dir.join("old.txt"), now, old);
        std::fs::create_dir(dir.join("sub")).unwrap();
        file_with_age(&dir.join("sub").join("old.png"), now, old);
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.png");
        file_with_age(&target, now, old);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, dir.join("link.png")).unwrap();

        sweep_old(dir, now, MAX_AGE);

        assert!(!dir.join("old.png").exists());
        assert!(dir.join("new.png").exists());
        assert!(dir.join("old.txt").exists());
        assert!(dir.join("sub").join("old.png").exists());
        assert!(target.exists());
        #[cfg(unix)]
        assert!(std::fs::symlink_metadata(dir.join("link.png")).is_ok());
    }

    #[test]
    fn sweep_of_a_missing_dir_is_a_no_op() {
        let tmp = tempfile::tempdir().unwrap();
        sweep_old(&tmp.path().join("nope"), SystemTime::now(), MAX_AGE);
    }
}
