//! Typed imports from the Power host. Call these inside a running guest.
//!
//! List any required capabilities in the plugin's manifest. Fallible imports return the
//! host's error message, including when a capability or file scope is missing.

use crate::bindings::power::plugin;

pub use plugin::commands::run as run_command;
pub use plugin::files::read as read_file;
pub use plugin::log::log;
pub use plugin::query::{
    get_active_view as active_view, get_overview as overview, get_palette as palette,
    get_settings as settings, get_status_fields as status_fields, local_time, now_ms,
};
pub use plugin::storage;
pub use plugin::timers::{start as start_timer, stop as stop_timer};
pub use plugin::topics::{subscribe, unsubscribe};
pub use plugin::types::{Arg, ArgValue, LogLevel, Topic};
