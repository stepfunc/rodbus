### 2.0.0 ###
* **Clients, servers and TLS have a new API in every language, and one call can now make all the reads of a poll in Rust.**
* :bell: Most programs need changes to move to 2.0. [Migrating from 1.x](https://docs.stepfunc.io/rodbus/2.0.0/guide/docs/migration) maps the old API to the new one in each language, and lists what can change without a build error. See [#426](https://github.com/stepfunc/rodbus/issues/426).
* :bell: Clients and servers are created in a new way: with builders such as `TcpClient` and `TcpServer` in Rust, which return a task to spawn, and from configuration classes in the bindings, where `ClientChannel` is now `Client`. See [#417](https://github.com/stepfunc/rodbus/issues/417), [#442](https://github.com/stepfunc/rodbus/pull/442), [#470](https://github.com/stepfunc/rodbus/pull/470) and [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: TLS configurations are created by what they trust: `trust_ca`, `trust_ca_any_name` or `pin_certificate`. See [#531](https://github.com/stepfunc/rodbus/pull/531) and [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: In Rust, match on a `RequestError`'s `kind()`. Timeouts and retry delays are a `Period`, and an `AddressRange` is made with `try_new`. See [#416](https://github.com/stepfunc/rodbus/issues/416), [#418](https://github.com/stepfunc/rodbus/issues/418) and [#468](https://github.com/stepfunc/rodbus/pull/468).
* :bell: In the bindings, `DeviceMap.add_device` returns a `Device`, whose `transaction` replaces `Server.update_database`. A `WriteHandler` returns `store` to have the server store the values. In .NET and Java, keep a reference to the `Server`, since a `Device` doesn't keep it running. See [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: In the bindings, a refused client request only returns or throws its error. It no longer fails its callback too, so code that waits for the callback alone would wait forever. See [#472](https://github.com/stepfunc/rodbus/pull/472).
* :bell: A client request's response timeout starts once the request was sent. Writing it has its own limit of 30 seconds, after which the request fails with an I/O error and the client reconnects. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bell: Disabling a client takes effect at once. Requests that are queued or waiting for a response fail with `NoConnection`, instead of finishing first. `enable`, `disable` and `set_decode_level` return at once and can't fail. See [#402](https://github.com/stepfunc/rodbus/issues/402), [#469](https://github.com/stepfunc/rodbus/pull/469) and [#493](https://github.com/stepfunc/rodbus/pull/493).
* :bell: In Rust, `default_retry_strategy()` waits at most 10 seconds between attempts instead of 60, as in the bindings. A TCP server needs a Tokio runtime with timers enabled, or its first reply panics. See [#442](https://github.com/stepfunc/rodbus/pull/442) and [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bell: The levels of `AppDecodeLevel` are `Nothing`, `Header` and `Values`. Log targets and the text of some lines changed, and a client's failed connection attempts are now warnings. In the bindings, RFC 3339 timestamps have microseconds and end in `Z`. See [#484](https://github.com/stepfunc/rodbus/pull/484), [#485](https://github.com/stepfunc/rodbus/pull/485), [#413](https://github.com/stepfunc/rodbus/issues/413), [#459](https://github.com/stepfunc/rodbus/pull/459), [#504](https://github.com/stepfunc/rodbus/pull/504), [#564](https://github.com/stepfunc/rodbus/pull/564) and [#391](https://github.com/stepfunc/rodbus/issues/391).
* :bell: The .NET bindings need .NET 8, and the Java bindings Java 17. Prebuilt bindings are no longer shipped for Linux x86, Linux ARMv7hf, Linux ARMv6 soft float or macOS x64. On ARMv7, use the ARMv6hf library. See [#424](https://github.com/stepfunc/rodbus/issues/424) and [#408](https://github.com/stepfunc/rodbus/issues/408).
* :bell: The minimum supported Rust version is 1.100, up from 1.94. The `tls` feature uses aws-lc-rs in place of *ring*, as the prebuilt bindings already did. The features `tls-aws-lc`, `enable-tls`, `serialization` and `crc` are gone. See [#474](https://github.com/stepfunc/rodbus/pull/474), [#419](https://github.com/stepfunc/rodbus/issues/419), [#400](https://github.com/stepfunc/rodbus/issues/400) and [#470](https://github.com/stepfunc/rodbus/pull/470).
* :shield: A TLS server runs up to 16 handshakes at once, so a peer that stalls its handshake no longer holds up other clients. It closes new connections while it's at that limit, which you can set. See [#405](https://github.com/stepfunc/rodbus/issues/405).
* :shield: TLS clients and servers no longer resume sessions. Every connection makes a full handshake, so a peer whose certificate has expired can't reconnect. See [#548](https://github.com/stepfunc/rodbus/pull/548).
* :shield: A server has 30 seconds to write a reply, then closes the connection or port, so a client that stops reading can't hold a session for good. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :shield: An exception in a C++, .NET or Java callback is printed, and the bindings answer for the callback: a write fails, and an authorization is denied. It no longer ends the process. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :shield: CI proves that a client or server session, from the bytes it receives to the bytes it sends, can't panic for any input. This leaves out logging, and your own handlers and callbacks. See [#453](https://github.com/stepfunc/rodbus/pull/453) and [#497](https://github.com/stepfunc/rodbus/pull/497).
* :star: You can now run Modbus on `no_std` platforms, without Tokio. The new `rodbus-core` crate has the client and the server, over TCP and RTU, and needs only a memory allocator. You provide the I/O, so it works with other async executors too. See [its documentation](https://docs.stepfunc.io/rodbus/2.0.0/rust/rodbus_core/) and [#413](https://github.com/stepfunc/rodbus/issues/413).
* :star: In Rust, `Channel::read_set` makes all the reads of a poll with one call and returns their values together. You choose each request, or the library plans them. It can send several before the first response arrives, which is faster on a connection with a delay. See [#414](https://github.com/stepfunc/rodbus/issues/414) and [#516](https://github.com/stepfunc/rodbus/issues/516).
* :star: A TCP client can limit how long it tries to connect. The bindings can also make a client reconnect after a number of response timeouts, as Rust already could. See [#418](https://github.com/stepfunc/rodbus/issues/418) and [#425](https://github.com/stepfunc/rodbus/issues/425).
* :star: TCP clients and servers can turn off `TCP_NODELAY`, with `no_delay` in Rust and `set_no_delay` in the bindings. It's on by default, as before. See [#558](https://github.com/stepfunc/rodbus/pull/558).
* :star: A server started on port 0 reports the port that the system chose, with `local_addr` in Rust and `get_local_port` in the bindings. See [#515](https://github.com/stepfunc/rodbus/pull/515) and [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bug: An RTU server on a line with other devices skips their answers. It read them as requests, so it could miss a request that followed one, or run a write whose bytes were part of one. Affects 1.6.0. See [#479](https://github.com/stepfunc/rodbus/pull/479).
* :bug: An RTU client no longer completes a request with the values of a late response to an earlier one. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bug: TLS clients and servers no longer leave part of a request or reply unsent when the connection's send buffer is full, which stalled the exchange until the next write. See [#436](https://github.com/stepfunc/rodbus/pull/436).
* :bug: A TLS server with an authorization handler no longer refuses a valid client certificate because of fields the role doesn't depend on, such as a subjectAltName with an otherName or a directoryName. See [#435](https://github.com/stepfunc/rodbus/pull/435).
* :bug: A TLS client whose host name resolves to several addresses tries the next one when a handshake fails. Each connection attempt used to stop at the first address that accepted a TCP connection. See [#543](https://github.com/stepfunc/rodbus/pull/543).
* :bug: A client can connect to an IPv6 link-local address, given as a `SocketAddr` with a scope. See [#494](https://github.com/stepfunc/rodbus/pull/494).
* :bug: In the bindings, using a client or a server from several threads or callbacks at once is no longer undefined behavior. No failure from it is known. See [#471](https://github.com/stepfunc/rodbus/pull/471).
* :bug: In the bindings, starting a server again with the device map of a failed start fails with `CONSUMED`. It used to create a server that answered nothing. See [#496](https://github.com/stepfunc/rodbus/pull/496).

### 1.6.0 ###
* :rotating_light: **Security advisory:** an unauthenticated peer could make a TCP or TLS server unavailable. Affects 0.9.0 through 1.5.0. See [GHSA-x8fh-359r-wgxm](https://github.com/stepfunc/rodbus/security/advisories/GHSA-x8fh-359r-wgxm), [#213](https://github.com/stepfunc/rodbus/pull/213) and [#214](https://github.com/stepfunc/rodbus/pull/214).
* :shield: **Hardened against panics.** Lints deny common sources of panics, and CI proves that parsing, answering requests and formatting replies can't panic for any input.
* :bell: **License update.** The license now prohibits using the library to build or test other implementations of the protocol, including by mining it with AI tools or using it as an oracle, and reserves AI training. See [#224](https://github.com/stepfunc/rodbus/pull/224).
* :bell: **`MinTlsVersion` is a minimum.** `V1_2` now allows TLS 1.3, and `V1_3` no longer allows TLS 1.2. See [#212](https://github.com/stepfunc/rodbus/pull/212).
* :bell: A request's timeout covers sending it; one that can't be sent in time fails with `Io(TimedOut)` and the connection is reopened. See [#215](https://github.com/stepfunc/rodbus/pull/215).
* :bell: A read whose range is empty or runs past address 0xFFFF fails with `InvalidRange` before anything is sent. See [#235](https://github.com/stepfunc/rodbus/pull/235).
* :bell: Out-of-range settings, such as a zero timeout or queue size or reversed retry bounds, are adjusted to valid values. See [#236](https://github.com/stepfunc/rodbus/pull/236), [#241](https://github.com/stepfunc/rodbus/pull/241) and [#302](https://github.com/stepfunc/rodbus/pull/302).
* :bell: Servers ignore requests for units they don't serve and validate requests as the standard requires. See [#274](https://github.com/stepfunc/rodbus/pull/274), [#277](https://github.com/stepfunc/rodbus/pull/277), [#280](https://github.com/stepfunc/rodbus/pull/280) and [#284](https://github.com/stepfunc/rodbus/pull/284).
* :bell: RTU readers resynchronize after a bad frame instead of reopening the port, and frames are separated by the required silence. See [#269](https://github.com/stepfunc/rodbus/pull/269), [#297](https://github.com/stepfunc/rodbus/pull/297) and [#345](https://github.com/stepfunc/rodbus/pull/345).
* :bell: Ordinary traffic no longer logs warnings; received frames log under `rodbus::common::frame`. See [#242](https://github.com/stepfunc/rodbus/pull/242), [#243](https://github.com/stepfunc/rodbus/pull/243) and [#346](https://github.com/stepfunc/rodbus/pull/346).
* :shield: TLS client handshakes time out after 5 seconds, and a request's write is bounded by its timeout. See [#215](https://github.com/stepfunc/rodbus/pull/215).
* :shield: Bindings: a TLS server without an authorization handler applies its address filter, and roles containing NUL are refused. See [#220](https://github.com/stepfunc/rodbus/pull/220) and [#221](https://github.com/stepfunc/rodbus/pull/221).
* :shield: Each file attached to a GitHub release has a build provenance attestation that `gh attestation verify` checks, and the jars on Maven Central are signed with a new key, `DFD7 6A43 C349 DBF5 46AB 9033 C6FB 909E 94CB 1619`. See [#384](https://github.com/stepfunc/rodbus/pull/384).
* :star: `Channel::shutdown()` and `ServerHandle::shutdown()` end a task while handles are still alive. See [#198](https://github.com/stepfunc/rodbus/pull/198).
* :star: Non-spawning `create_*_server_task()` functions return a `ServerTask` for the caller to spawn. See [#188](https://github.com/stepfunc/rodbus/pull/188).
* :star: Configuration and task types implement `Debug`, without key material. See [#240](https://github.com/stepfunc/rodbus/pull/240).
* :star: Prebuilt C/C++ bindings for 32-bit x86 Linux (`i686-unknown-linux-gnu`). See [#370](https://github.com/stepfunc/rodbus/pull/370).
* :bug: The client ignores responses from a unit it didn't address. See [#223](https://github.com/stepfunc/rodbus/pull/223).
* :bug: IPv4 address filters match IPv4-mapped peers on dual-stack servers. See [#260](https://github.com/stepfunc/rodbus/pull/260).
* :bug: Bindings: a single coil write returns the `WriteHandler`'s exception instead of always `ILLEGAL_DATA_ADDRESS`. See [#364](https://github.com/stepfunc/rodbus/pull/364).
* :bug: Other fixes. See [#218](https://github.com/stepfunc/rodbus/pull/218), [#222](https://github.com/stepfunc/rodbus/pull/222) and [#247](https://github.com/stepfunc/rodbus/pull/247).
* :wrench: `Channel` request methods take `&self`. See [#191](https://github.com/stepfunc/rodbus/pull/191).
* :wrench: The prebuilt C/C++ and .NET library is about 25% smaller. See [#298](https://github.com/stepfunc/rodbus/pull/298) and [#319](https://github.com/stepfunc/rodbus/pull/319).
* :wrench: The prebuilt bindings use AWS-LC for TLS on every platform, which adds post-quantum key exchange to the musl and 32-bit ARM libraries. See [#359](https://github.com/stepfunc/rodbus/pull/359).
* :book: The guide is reorganized and corrected, with the same examples in every language. See [#362](https://github.com/stepfunc/rodbus/pull/362) and [#366](https://github.com/stepfunc/rodbus/pull/366).

### 1.5.0 ###
* :star: Add non-spawning `create_tcp_client_task_with_options()`, `create_tls_client_task_with_options()`, and `create_rtu_client_task()` that return a `ClientTask` for the caller to spawn, enabling custom task instrumentation. See [#180](https://github.com/stepfunc/rodbus/pull/180).
* :lock: Update `rustls-webpki` to 0.103.13 to resolve [RUSTSEC-2026-0098](https://rustsec.org/advisories/RUSTSEC-2026-0098.html), [RUSTSEC-2026-0099](https://rustsec.org/advisories/RUSTSEC-2026-0099.html), and [RUSTSEC-2026-0104](https://rustsec.org/advisories/RUSTSEC-2026-0104.html). The two name-constraint advisories (0098, 0099) are theoretically reachable during TLS handshake but require certificate misissuance to exploit; the CRL panic (0104) is unreachable as Rodbus does not use CRLs.
* :star: TCP client performance optimizations: ~33% fewer heap allocations and ~3.4% fewer instructions per request, including an iterative MBAP parser and `ExactSizeIterator` impls for the response iterators. See [#177](https://github.com/stepfunc/rodbus/pull/177).
* :bug: Fix a `ReadBuffer` shift condition that, in a rare buffer-full edge case, caused a spurious disconnect (no data corruption). See [#177](https://github.com/stepfunc/rodbus/pull/177).
* :star: Add configurable limit on consecutive client response timeouts. See [#166](https://github.com/stepfunc/rodbus/pull/166).
* :wrench: Use aws-lc-rs crypto provider for TLS on most platforms. See [#164](https://github.com/stepfunc/rodbus/pull/164).
* :wrench: Tunable connection logging to reduce verbosity during disrupted communication. See [#163](https://github.com/stepfunc/rodbus/pull/163).
* :star: Add `spawn_tcp_client_task_with_options()` with extensible `ClientOptions` builder API. See [#161](https://github.com/stepfunc/rodbus/pull/161).
* :bug: Fix bad default upper limit in retry strategy. See [#158](https://github.com/stepfunc/rodbus/pull/158).
* :wrench: PartialEq and Debug consistently applied to public API. See [#157](https://github.com/stepfunc/rodbus/pull/157).
* :star: Support serde on configuration types with new `serialization` feature. See [#156](https://github.com/stepfunc/rodbus/pull/156).
* :wrench: rodbus-client modernization with serial support and improved error handling. See [#152](https://github.com/stepfunc/rodbus/pull/152).

### 1.4.0 ###
* :wrench: Avoid task spawning in client FFI methods. See [#136](https://github.com/stepfunc/rodbus/pull/136).
* :wrench: Requests in the client API now fail immediately while the client is connecting.

### 1.3.1 ###
* :bug: Fix issue with master channels not properly exiting and thrashing CPU. See [#120](https://github.com/stepfunc/rodbus/issues/120).

### 1.3.0 ###
* :wrench: Update to rustls 0.21 which allows peer names with IP addresses in the SAN extension.
* :wrench: Move common TLS configuration to its own crate shared with our Modbus library.
* :star: PEM parser now supports extracting PKCS#1 private keys, i.e. PEM files with `BEGIN RSA PRIVATE KEY`.
* :book: Documentation improvements in the bindings via [oo-bindgen 0.8.3](https://github.com/stepfunc/oo_bindgen/blob/main/CHANGELOG.md).

### 1.2.0 ###
* :star: Add a mechanism to the bindings to shut down the Runtime with a timeout. See [#110](https://github.com/stepfunc/rodbus/pull/110).

### 1.1.0 ###
* :star: Enable TCP_NODELAY for client and server sockets. See [#99](https://github.com/stepfunc/rodbus/pull/99).
* :star: Enable full link-time optimization (LTO) in release builds. See [#103](https://github.com/stepfunc/rodbus/pull/103).
* :star: Add support for 3 MUSL Linux targets to C/C++ and .NET. See [#104](https://github.com/stepfunc/rodbus/pull/104).
* :star: Use only dependencies from crates.io allowing first release there. See [#106](https://github.com/stepfunc/rodbus/pull/106).
* :star: Internal refactoring to promote code reuse with DNP3. See: [#100](https://github.com/stepfunc/rodbus/pull/100), [#101](https://github.com/stepfunc/rodbus/pull/101), [#102](https://github.com/stepfunc/rodbus/pull/102).

### 1.0.0 ###
* :star: Add Modbus Security (TLS) support. See [#52](https://github.com/stepfunc/rodbus/pull/52).
* :star: Add RTU support. See [#56](https://github.com/stepfunc/rodbus/pull/56).
* :star: Dynamic protocol decoding. See [#61](https://github.com/stepfunc/rodbus/pull/66).
* :star: Resolve host names on client. See [#68](https://github.com/stepfunc/rodbus/pull/68).
* :star: Add communication channel state callbacks. See [#77](https://github.com/stepfunc/rodbus/issues/77).
* :star: TCP/TLS server can now filter incoming connections based on IP. See [#87](https://github.com/stepfunc/rodbus/pull/87).
* :bug: Properly reset TCP connection retry timeout on success. See [#82](https://github.com/stepfunc/rodbus/issues/82).

### 0.9.1 ###
* Client callbacks are now not blocking.
  See [#53](https://github.com/stepfunc/rodbus/pull/53).
* :bug: Fix leak of `tracing::Span` in bindings.
  See [#53](https://github.com/stepfunc/rodbus/pull/53).
* :star: Add Linux AArch64 support in Java and .NET.
  See [#51](https://github.com/stepfunc/rodbus/pull/51).

### 0.9.0 ###
* :tada: First official release
