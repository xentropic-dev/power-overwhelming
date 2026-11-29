//! Build a Power Overwhelming v2 plugin as a WebAssembly component.

#[doc(hidden)]
#[allow(clippy::too_many_arguments)] // Canonical ABI shims flatten WIT records into parameters.
pub mod bindings {
    wit_bindgen::generate!({
        path: ["../wit/ui.wit", "../wit/plugin.wit"],
        world: "power:plugin/plugin@0.2.0",
        generate_all,
        additional_derives: [PartialEq],
        pub_export_macro: true,
    });
}

pub use bindings::{Guest as Plugin, power::plugin::types};

pub mod host;
pub mod ui;

/// Export the v2 plugin implemented by the given type.
///
/// Implement [`Plugin`] for the type and invoke this macro once in your guest crate.
#[macro_export]
macro_rules! export {
    ($plugin:ident) => {
        $crate::bindings::export!($plugin with_types_in $crate::bindings);
    };
}
