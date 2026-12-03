//! O daemon do TYBA num host SSH (feature remoto, bloco R1). Só Linux e
//! macOS: o cliente Windows não tem ControlMaster (fora do 2.0).

pub mod install;
pub mod locate;
pub mod manifest;

pub use install::{install, InstallError, Installed};
pub use locate::{locate, LocateError, Located, Target};
