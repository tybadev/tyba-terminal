//! O daemon do TYBA num host SSH (feature remoto, bloco R1). Só Linux e
//! macOS: o cliente Windows não tem ControlMaster (fora do 2.0).

pub mod bundle;
pub mod install;
pub mod locate;

pub use install::{install, InstallError, Installed};
pub use locate::{locate, LocateError, Located, Target};
