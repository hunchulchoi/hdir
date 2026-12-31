//! The shell in a panel (HDIR-400, `docs/shell.md`): what goes to it
//! ([`keys`]), what it shows ([`screen`]), the program itself ([`pty`]),
//! what it has in the background ([`jobs`]),
//! what a server says of one that runs there ([`server`]) and what Windows
//! says of one here ([`win`]).

pub mod jobs;
pub mod keys;
pub mod pty;
pub mod screen;
pub mod server;
pub mod win;
