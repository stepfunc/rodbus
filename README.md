![Step Function I/O](./sfio_logo.png)

Commercial Modbus library by [Step Function I/O](https://stepfunc.io/): clients and servers in safe Rust,
with bindings for C, C++, .NET and Java.

- [rodbus](rodbus/README.md): clients and servers on Tokio, over TCP, TLS and serial ports. Start here.
  The bindings are built on it.
- [rodbus-core](rodbus-core/README.md): the `no_std` sans-I/O sessions that rodbus runs, for embedded
  targets and for applications with a runtime or an I/O loop of their own.

A user guide and documentation may be found [here](https://stepfunc.io/products/libraries/modbus/). 

Refer to the [CHANGELOG](CHANGELOG.md) for a release history.

Maintainers: see [RELEASE.md](RELEASE.md) for how to cut a release.

# License

This software is publicly available under a non-commercial / non-production license, but it is not
"open source". See [`LICENSE.txt`](LICENSE.txt) for the terms and
[https://stepfunc.io/contact/](https://stepfunc.io/contact/) for commercial licensing.

### AI-assisted development

Subject to the applicable license, AI assistants are welcome for evaluating, integrating, debugging,
and testing this library and for authorized maintenance. Section 2.6 prohibits using the library,
its source, documentation, tests, binaries, or derived materials to design, develop, specify, test,
validate, or improve any other implementation of a protocol it implements, including through
requirement extraction or use as a reference, oracle, or test peer. This applies regardless of
commercial, open-source, private, or competitive status, subject to the exceptions in the agreement.
The license does not permit redistributing the software, including sending it to an AI service for
any of those purposes. Text and data mining rights, including for AI training, are reserved subject
to the permissions and exceptions stated in Section 3.3. This summary does not amend the license. See
[`LICENSE.txt`](LICENSE.txt) and [`AGENTS.md`](AGENTS.md).
