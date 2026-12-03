//! O daemon do TYBA num host SSH (feature remoto, bloco R1). Só Linux e
//! macOS: o cliente Windows não tem ControlMaster (fora do 2.0).

pub mod hello_list;
pub mod locate;

pub use hello_list::{hello_list, HelloList, HelloListError};
pub use locate::{locate, LocateError, Located, Target};
