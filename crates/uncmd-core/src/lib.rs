//! UI-independent core of uncmd (uncommander).
//!
//! - [`listing`]: read and sort directory contents
//! - [`archive`]: browse zip / tar / tar.gz archives
//! - [`remote`]: SFTP and FTP file systems
//! - [`ops`]: background jobs (copy, move, delete, extract, pack, upload,
//!   download) with progress, cancellation and overwrite conflicts
//! - [`settings`]: persisted user settings
//! - [`system`]: volume roots, config/home folders, opening files with the OS
//! - [`util`]: formatting helpers

pub mod archive;
pub mod command;
pub mod dirsize;
pub mod listing;
pub mod ops;
pub mod remote;
pub mod search;
pub mod settings;
pub mod system;
pub mod textcodec;
pub mod thumbnail;
pub mod util;

pub use listing::{Entry, SortKey};
pub use ops::{Conflict, Job, Operation, Phase, Progress, Resolution, Target};
