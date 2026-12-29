#![cfg(target_os = "macos")]
pub mod cleanup;
pub mod process;
pub mod scanner;
pub mod telemetry;

pub use cleanup::{TrashOutcome, default_user_trash_dir, move_to_trash, restore_from_trash};
pub use process::{inspect_process_identity, terminate_verified_process};
pub use scanner::{LiveDisk, inspect_node_identity, scan_directory, volume_space};
pub use telemetry::SystemCollector;
