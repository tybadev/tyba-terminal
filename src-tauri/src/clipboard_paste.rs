//! O que o ⌘V / Ctrl+V cola num painel: texto ou imagem.
//!
//! Com só uma imagem na área de transferência (print, imagem copiada do
//! navegador) não há texto para colar, e o paste morria vazio — nada chegava
//! ao PTY. Arrastar a mesma imagem funcionava porque o drop cola o CAMINHO do
//! arquivo, e o Claude Code e o Codex anexam a imagem de um caminho colado.
//! Aqui a imagem vira um PNG num diretório temporário do TYBA e o paste segue
//! o caminho do drop: o painel recebe o caminho, sem Enter.
//!
//! Texto ganha sempre: imagem só entra quando não há texto nenhum.

use std::path::{Path, PathBuf};

use serde::Serialize;
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

/// A resposta do core ao webview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ClipboardPaste {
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
    text: Option<String>,
    image: impl FnOnce() -> Option<Result<String, String>>,
) -> Result<ClipboardPaste, String> {
    if let Some(text) = text.filter(|t| !t.is_empty()) {
        return Ok(ClipboardPaste::Text { text });
    }
    match image() {
        Some(path) => Ok(ClipboardPaste::Image { path: path? }),
        None => Ok(ClipboardPaste::Empty),
    }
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
        .map_err(|e| format!("criar {}: {e}", dir.display()))
}

/// Lê a área de transferência do sistema e decide. Bloqueia (codificar o
/// PNG): chamar fora da main thread.
pub fn read(app: &AppHandle) -> Result<ClipboardPaste, String> {
    let clipboard = app.clipboard();
    decide(clipboard.read_text().ok(), || {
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
        let got = decide(Some("git status".into()), || {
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
        let got = decide(None, || Some(Ok("/tmp/tyba-paste/a.png".into())));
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
        let got = decide(Some(String::new()), || Some(Ok("/x.png".into())));
        assert_eq!(
            got,
            Ok(ClipboardPaste::Image {
                path: "/x.png".into()
            })
        );
    }

    #[test]
    fn nothing_at_all_is_empty() {
        assert_eq!(decide(None, || None), Ok(ClipboardPaste::Empty));
    }

    #[test]
    fn a_failed_save_is_an_error_not_a_silent_empty() {
        let got = decide(None, || Some(Err("disco cheio".into())));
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
}
