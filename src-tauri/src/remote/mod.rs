//! O daemon do TYBA num host SSH (feature remoto, bloco R1). Só Linux e
//! macOS: o cliente Windows não tem ControlMaster (fora do 2.0).

pub mod agent_events;
pub mod back;
mod bridge;
pub mod bundle;
pub mod flow;
pub mod hello_list;
pub mod hooks;
pub mod install;
pub mod link;
pub mod locate;
pub mod open;
pub mod previous;
pub mod relay;
pub mod spawn;
pub mod state;

pub use hello_list::{hello_list, HelloList, HelloListError};
pub use install::{install, InstallError, Installed};
pub use locate::{locate, LocateError, Located, Target};
