//! L5 on Windows (ADR-006): the scanner, the Recycle Bin mover, Quit and telemetry, with the same functions as
//! `samo-macos`. Each app takes the platform crate of the OS it is built for; on any other OS this crate is empty.
#![cfg(windows)]

pub mod cleanup;
pub mod identity;
pub mod process;
pub mod scanner;
pub mod telemetry;
mod tools;

pub use cleanup::{
    BinRaise, RecyclePlan, TrashOutcome, can_recycle, default_user_trash_dir, make_room,
    move_to_trash, recycle_plan, restore_from_trash,
};
pub use identity::inspect_node_identity;
pub use process::{inspect_process_identity, is_process_running, terminate_verified_process};
pub use scanner::{LiveDisk, scan_directory, volume_space};
pub use telemetry::SystemCollector;
