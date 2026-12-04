//! VI Scripting: a scripting runtime for GTA VI running under VIctory. VIctory loads this DLL
//! (`VICTORY_LOAD_DLLS`) and calls `victory_on_title_mapped` before the game's first instruction.

pub mod console;
pub mod game;
pub mod host;
pub mod keys;
pub mod log;
pub mod memory;
pub mod natives;
pub mod paths;
pub mod perf;
pub mod scripting;

use std::panic::{AssertUnwindSafe, catch_unwind};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// # Safety
/// Called once by VIctory with the mapped game, before any of its code runs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_on_title_mapped(info: *const game::TitleInfo) -> i32 {
    catch_unwind(AssertUnwindSafe(|| match unsafe { info.as_ref() } {
        Some(info) => host::start(info),
        None => -1,
    }))
    .unwrap_or(-2)
}
