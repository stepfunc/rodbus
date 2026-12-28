// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// The README's links suit the repository and crates.io. In rustdoc these definitions come first, so
// they take the place of the README's: the modules in these docs, and the examples as the
// published crate has them, in the release the docs are built from
#![doc = concat!(
    "[driver]: crate::driver\n",
    "[client]: crate::client\n",
    "[server]: crate::server\n",
    "[app]: crate::app\n",
    "[decode]: crate::decode\n",
    "[blocking-server]: https://docs.rs/crate/rodbus-core/",
    env!("CARGO_PKG_VERSION"),
    "/source/examples/blocking_server.rs\n",
    "[blocking-client]: https://docs.rs/crate/rodbus-core/",
    env!("CARGO_PKG_VERSION"),
    "/source/examples/blocking_client.rs\n\n",
)]
#![doc = include_str!("../README.md")]
#![cfg_attr(not(test), no_std)]
// docs.rs builds the documentation with `docsrs` set, so it shows which items need a feature
#![cfg_attr(docsrs, feature(doc_cfg))]
// the asserts that panic (listed in clippy.toml) are denied outside of test builds, and check
// results in them
#![cfg_attr(not(test), deny(clippy::disallowed_macros))]
#![cfg_attr(
    test,
    expect(clippy::disallowed_macros, reason = "tests check results with asserts")
)]
// keep library functions short, at the limit clippy.toml sets; tests are exempt
#![cfg_attr(not(test), deny(clippy::too_many_lines))]
// keep library and test code flat, at the limit clippy.toml sets
#![deny(clippy::excessive_nesting)]
// deny unwrap, expect, the panic macros, indexing, unchecked arithmetic, as conversions, the std
// methods and types that can panic (listed in clippy.toml), output and discarded values;
// clippy.toml allows unwrap, expect, panic and indexing in test code
#![deny(
    clippy::unwrap_used,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::panic,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented,
    clippy::panic_in_result_fn,
    clippy::unwrap_in_result,
    clippy::string_slice,
    clippy::exit,
    clippy::mem_forget,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::dbg_macro,
    clippy::infinite_loop,
    clippy::needless_continue,
    clippy::large_futures,
    clippy::large_stack_arrays,
    clippy::iter_over_hash_type,
    clippy::float_cmp,
    clippy::lossy_float_literal,
    clippy::assertions_on_result_states,
    clippy::let_underscore_untyped,
    clippy::let_underscore_future,
    let_underscore_drop,
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    missing_debug_implementations
)]

extern crate alloc;
#[cfg(all(feature = "std", not(test)))]
extern crate std;

// first, so that its logging macros are in scope in every module declared after it
#[macro_use]
mod fmt;

pub mod app;
pub mod client;
pub mod decode;
pub mod driver;
mod frame;
pub mod server;

#[cfg(all(test, rodbus_no_panic))]
mod no_panic_check;
#[cfg(test)]
mod test_support;
