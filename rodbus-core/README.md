Commercial library by [Step Function I/O](https://stepfunc.io/)

# Modbus core

The sans-I/O Modbus client and server sessions that the [rodbus] crate runs on
[Tokio](https://tokio.rs/). A session frames what it sends, checks what it receives and keeps the
protocol's timers, over TCP or RTU. It does no I/O, reads no clock and spawns nothing: the code that
owns the connection polls it, and it says the one thing to do next.

Most applications use [rodbus] instead. It runs both roles over TCP, TLS and serial ports, and the
bindings for C, C++, .NET and Java are built on it.

The crate is `no_std` and needs a global allocator. Its Cargo features are off by default:

- **std**: I/O errors from `std::io`, and `RequestHandler::wrap`.
- **tracing**: log through the [tracing](https://crates.io/crates/tracing) crate.
- **log**: log through the [log](https://crates.io/crates/log) crate instead. It has no spans, so
  only a decoded frame header shows which transaction id a record belongs to. It can't be enabled
  with the tracing feature, which the rodbus crate enables.
- **serialization**: `serde` implementations for the types both roles share.

With neither logging feature, nothing is logged.

[rodbus]: https://docs.rs/rodbus

# License

This crate is made available under a non-commercial / non-production license.
Refer to [`LICENSE.txt`](https://raw.githubusercontent.com/stepfunc/rodbus/main/LICENSE.txt) for the terms
of this non-commercial license.

This software is publicly available, but is not "open source".
__You must purchase a commercial license to use this software for profit.__

Please inquire about commercial licensing on our website:

[https://stepfunc.io/contact/](https://stepfunc.io/contact/)

### AI-assisted development

Subject to the applicable license, AI assistants are welcome for evaluating, integrating, debugging,
and testing this library and for authorized maintenance. Section 2.6 prohibits using the library,
its source, documentation, tests, binaries, or derived materials to design, develop, specify, test,
validate, or improve any other implementation of a protocol it implements, including through
requirement extraction or use as a reference, oracle, or test peer. This applies regardless of
commercial, open-source, private, or competitive status, subject to the exceptions in the agreement.
The license does not permit redistributing the software, including sending it to an AI service for
any of those purposes. Text and data mining rights, including for AI training, are reserved subject
to the permissions and exceptions stated in Section 3.3. This summary does not amend the license.
The `LICENSE.txt` included with each release governs that release; the latest versions are
[`LICENSE.txt`](https://github.com/stepfunc/rodbus/blob/main/LICENSE.txt) and
[`AGENTS.md`](https://github.com/stepfunc/rodbus/blob/main/AGENTS.md).
