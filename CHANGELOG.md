### 2.0.0 ###
* :bell: The minimum supported Rust version is 1.100, up from 1.94. See [#474](https://github.com/stepfunc/rodbus/pull/474).
* :bell: Remove `CallbackSession`, deprecated since 1.4.0. Use `Channel`. See [#437](https://github.com/stepfunc/rodbus/pull/437).
* :bell: Remove the `serialization` feature, which added serde support to configuration types. To load a configuration with serde, define your own types and convert them. See [#400](https://github.com/stepfunc/rodbus/issues/400).
* :bell: A client request's response timeout starts once the request was sent, so it no longer covers the time to send it. Writing it has its own limit of 30 seconds, after which the request fails with `RequestErrorKind::Io` and the connection or port is reopened. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bell: A TCP server needs a Tokio runtime with timers enabled, as the other servers and the clients already did. Without them, its first reply panics. `#[tokio::main]` and `Builder::enable_all()` enable them, and `Builder::enable_io()` alone doesn't. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bell: `RequestError` is opaque. Match on `err.kind()`, a `RequestErrorKind`, which still holds a server's exception code; the error's text gives the cause. `FrameParseError`, `AduParseError` and `InternalError` are no longer public, nor are the conversions into `RequestError`, `Shutdown` and `FfiChannelError` from I/O, Tokio and `scursor` errors. See [#416](https://github.com/stepfunc/rodbus/issues/416).
* :bell: `RequestHandler` no longer requires `Send + 'static`. Generic code that runs a server must add those bounds to its handler type, and a `dyn RequestHandler` held in a handler becomes `dyn RequestHandler + Send`. See [#413](https://github.com/stepfunc/rodbus/issues/413).
* :bell: `Channel::enable` and `Channel::disable` are no longer `async` and return nothing, so remove the `.await` and the error handling. They return at once and never fail. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bell: Disabling a client takes effect at once, even while it connects or waits for a response. Requests made before it no longer go first: those queued or waiting for a response fail with `NoConnection`, and the server may still execute one that was sent. To let them finish, await them before you disable the channel. A request still queued when the channel is enabled can be sent instead of failing. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bell: Shutting down a client no longer interrupts a listener update, so a `Listener` that never completes one keeps the client's task alive. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bell: `Listener::update` is an `async fn` without a default body, and `MaybeAsync` is gone. It can borrow the listener's own fields across an `.await`. Pass the listener itself to `listener`, without a `Box`. `dyn Listener` no longer compiles, so to choose a listener at run time, call `listener` in each branch. See [#512](https://github.com/stepfunc/rodbus/pull/512).
* :bell: Response timeouts and retry delays are a `Period`, a duration of at least 1 millisecond. Pass `Period::from_secs(1)`, or `Period::saturating(duration)` for a `Duration`, to `RequestParam::new` and `doubling_retry_strategy`, and return one from a `RetryStrategy`. The fields of `RequestParam` are private, so create it with `new`. A response timeout above zero but under 1 millisecond, or a shorter delay from a custom `RetryStrategy`, is raised to 1 millisecond, where it was used as given. See [#418](https://github.com/stepfunc/rodbus/issues/418).
* :bell: `TlsError` is opaque, and its text gives the cause. The bindings lose the parameter errors for an invalid peer certificate, local certificate and private key, which have been reported as a bad TLS configuration since 1.3.0. The numbers of the parameter errors after them change. See [#115](https://github.com/stepfunc/rodbus/issues/115).
* :bell: `InvalidRequest` is gone: `WriteMultiple::try_new` fails with `InvalidRange`, whose `CountTooLargeForType` now holds the count as a `usize`. The bindings lose the parameter error `INVALID_REQUEST`, so check for `INVALID_RANGE`, which reads already gave for the same mistakes. The numbers of the parameter errors after it change. See [#491](https://github.com/stepfunc/rodbus/pull/491).
* :bell: The bindings lose the request error `BAD_ARGUMENT`, which nothing returned. The numbers of the Modbus exceptions after it change. See [#496](https://github.com/stepfunc/rodbus/pull/496).
* :bell: The `tls` feature uses [aws-lc-rs](https://crates.io/crates/aws-lc-rs) for cryptography instead of *ring*, which adds post-quantum key exchange, as in the prebuilt bindings. The `tls-aws-lc` and `enable-tls` features are gone. Use `tls`. See [#419](https://github.com/stepfunc/rodbus/issues/419).
* :bell: `TlsServerConfig::new`, `CertificateMode` and the deprecated `TlsClientConfig::new` are gone from the Rust API. For servers and clients, `trust_ca` replaces `full_pki` and `AuthorityBased`, and `pin_certificate` replaces `self_signed` and `SelfSigned`. Each takes a `TlsIdentityFiles` with the paths of your certificate and private key, and the key's password if it's encrypted (`with_password`). A client that passed `None` as the server name uses `trust_ca_any_name`. The conversion of `MinTlsVersion` into a type of `sfio-rustls-config` is gone too. See [#466](https://github.com/stepfunc/rodbus/pull/466) and [#531](https://github.com/stepfunc/rodbus/pull/531).
* :bell: `DataBits`, `FlowControl`, `Parity` and `StopBits` are types of `rodbus`, no longer `tokio-serial`'s. They have the same variants, but not its `Display`, its serde support, or its conversions from and into numbers and text. The fields of `SerialSettings` are private, so it can't be a constant or be read back. Start from its default: `SerialSettings::default().baud_rate(19200)`. See [#420](https://github.com/stepfunc/rodbus/issues/420).
* :bell: An `AddressRange` is always valid. Its fields are private: make one with `AddressRange::try_new`, a `const fn` that replaces `try_from`, and read it with `start()` and `count()`. `WriteMultiple::try_new` replaces `WriteMultiple::from`. See [#468](https://github.com/stepfunc/rodbus/pull/468).
* :bell: `ServerHandle::set_decode_level` is no longer `async` and returns nothing, so remove the `.await` and the error handling. It has no effect once the server has stopped, and is no longer logged. In the bindings, it can be called from a callback, and doesn't fail once the runtime has shut down. See [#469](https://github.com/stepfunc/rodbus/pull/469).
* :bell: `Channel::set_decode_level` is no longer `async` and returns nothing either. A client takes the level at its next step instead of after the requests queued before it. In the bindings, it no longer fails when the request queue is full or the channel has shut down. See [#493](https://github.com/stepfunc/rodbus/pull/493).
* :bell: The field `DecodeLevel.app` is `application`, in Rust and in the bindings. See [#469](https://github.com/stepfunc/rodbus/pull/469).
* :bell: The levels of `AppDecodeLevel` are `Nothing`, `Header` and `Values`, in Rust and in the bindings. `Header` replaces `FunctionCode` and `DataHeaders`, and logs one line per message. `Values` replaces `DataValues`. See [#484](https://github.com/stepfunc/rodbus/pull/484) and [#485](https://github.com/stepfunc/rodbus/pull/485).
* :bell: The `spawn_*` and `create_*` functions of clients and servers are gone from the Rust API, and so is `ClientOptions`. Build clients with `TcpClient` and `RtuClient`, and servers with `TcpServer` and `RtuServer`, then spawn the task they return. For a listener you bound yourself, use `TcpServer::from_listener`. The maximum of sessions, queued requests or response timeouts is a `NonZeroUsize`. The task always runs in a span of the library, so to log it under a span of your own, call `task`, or await `bind`, inside that span: instrumenting `run` no longer does it. See [#470](https://github.com/stepfunc/rodbus/pull/470).
* :bell: Remove the `crc` feature, which did nothing. See [#470](https://github.com/stepfunc/rodbus/pull/470).
* :bell: `ServerHandlerMap::get` takes `&self` and returns a shared reference. To replace a handler, use `add`. See [#471](https://github.com/stepfunc/rodbus/pull/471).
* :bell: `ServerHandlerType<T>` is `Arc<Mutex<T>>`, without a `Box` around the handler, and `RequestHandler::wrap` returns it. Code that names the old type, or builds one without `wrap`, drops the `Box`, and a lock guard's `as_mut()` becomes `&mut *guard`. See [#492](https://github.com/stepfunc/rodbus/pull/492).
* :bell: A server handler's `write_multiple_coils` and `write_multiple_registers` take `Bits` and `Registers`, which replace `WriteCoils` and `WriteRegisters`. Loop over the values themselves or call `iter()`, in place of the field `iterator`, and call `range()` for the addresses. `BitIterator` and `RegisterIterator` are no longer `Copy`. See [#520](https://github.com/stepfunc/rodbus/pull/520).
* :bell: In the bindings, check the error a client request returns. A request refused because the queue is full, the channel was shut down or its range is too large no longer fails its callback with `SHUTDOWN` as well, so code that waits for the callback alone would wait forever. An accepted request still calls it exactly once. See [#472](https://github.com/stepfunc/rodbus/pull/472).
* :bell: The .NET bindings target .NET 8 instead of .NET Standard 2.0, so they no longer support .NET Framework or .NET Core. They use nullable reference types and can be published trimmed or with NativeAOT. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bell: The Java bindings need Java 17 instead of Java 8. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bell: In the bindings, shutting down a client or a server doesn't free it. Later requests and database updates on it fail with `SHUTDOWN`. C and C++ gain a `shutdown` for the runtime, clients and servers. In .NET and Java, a garbage-collected one is still shut down. In Java, a pending request no longer keeps its client alive, so keep a reference to it, and classes have no `finalize()`. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bell: In C, a null string, output pointer or string in a struct is refused with `NULL_PARAMETER` instead of crashing. In C++, a null callback interface throws `std::invalid_argument`. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bell: In C and C++, a string that isn't UTF-8 is refused with `INVALID_UTF8`. The path of a serial port, the paths and password of a TLS server and the addresses of an address filter had the wrong bytes replaced, and a client's host and a server's address failed with `INVALID_IP_ADDRESS`. See [#500](https://github.com/stepfunc/rodbus/pull/500).
* :bell: In the bindings, durations saturate instead of wrapping or throwing, and a negative one is 0. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bell: In the bindings, `ClientChannel` is `Client`, and its `create_tcp`, `create_tls` and `create_rtu` take a configuration and a listener. Create a `TcpClientConfig` with the host and port, or an `RtuClientConfig` with the path and serial settings. Setters replace the arguments for the queue size, the retry strategy and the decode level, and an option you don't set has the same default as in Rust. `enable`, `disable` and `set_decode_level` return nothing. See [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: In the bindings, `TlsClientConfig` and `TlsServerConfig` are classes, created with `trust_ca`, `trust_ca_any_name` (clients only) or `pin_certificate`, which replace `certificate_mode`, `dns_name` and `allow_server_name_wildcard`. Each takes a `TlsIdentityFiles` with the paths of your certificate and private key, reports a problem with the files at once, and can be used for any number of clients or servers. The parameter error `INVALID_DNS_NAME` is now `INVALID_SERVER_NAME`. See [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: In Java, a request returns a `CompletableFuture` instead of a `CompletionStage`, so `toCompletableFuture()` is no longer needed. Its continuations run on the common pool instead of the library's thread, so a slow one no longer holds up the library. See [#425](https://github.com/stepfunc/rodbus/issues/425).
* :bell: Log targets follow the new module layout, and some now start with `rodbus_core`. Update log filters that name a module inside `rodbus`. See [#413](https://github.com/stepfunc/rodbus/issues/413).
* :shield: A TLS server runs its handshakes concurrently, up to 16 at once or as `TcpServer::max_handshakes` sets, and closes a new connection over that limit at once, so a peer that stalls its handshake no longer holds up other clients. See [#405](https://github.com/stepfunc/rodbus/issues/405).
* :shield: A server has 30 seconds to write a reply, then closes the connection or port, so a client that stops reading can't hold up that write, and its session, for good. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :shield: An exception that escapes a callback no longer ends a .NET or Java process, and is no longer undefined behavior in C++. The bindings print it, and answer for the callback: a write fails with `SERVER_DEVICE_FAILURE`, and an authorization is denied. A database callback that throws keeps the changes it made, and the call that ran it succeeds. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :shield: CI proves that a client or server session, from the bytes it receives to the bytes it sends, can't panic for any input. This leaves out logging, and your own handlers and callbacks. See [#453](https://github.com/stepfunc/rodbus/pull/453) and [#497](https://github.com/stepfunc/rodbus/pull/497).
* :star: `TcpServer` and `RtuServer` build Rust servers with optional settings and return a `ServerTask` that runs in the server's tracing span. See [#417](https://github.com/stepfunc/rodbus/issues/417).
* :star: `TcpServer::bind` returns a `TcpServerHandle`, whose `local_addr` gives the port of a server bound to port 0. It converts into a `ServerHandle`. See [#515](https://github.com/stepfunc/rodbus/pull/515).
* :star: `TcpClient` and `RtuClient` build Rust clients with optional settings and return a `Channel` and a `ClientTask` that runs in the client's tracing span. See [#442](https://github.com/stepfunc/rodbus/pull/442).
* :star: `TcpClient::connect_timeout` limits how long a client tries to connect to each address of its host. Without it, the operating system sets the limit, as before. See [#418](https://github.com/stepfunc/rodbus/issues/418).
* :star: Bindings: `TcpClientConfig` has the options of the Rust client that the bindings lacked: a connect timeout, a maximum number of consecutive response timeouts, and how much the client logs about its connection. See [#425](https://github.com/stepfunc/rodbus/issues/425).
* :star: `Channel::read_set` makes all the reads of a poll with one call and returns their values together, looked up by address. A `ReadSet` holds the reads: you choose each request, or the library plans them. See [#414](https://github.com/stepfunc/rodbus/issues/414) and [#516](https://github.com/stepfunc/rodbus/issues/516).
* :star: `TcpClient::max_in_flight` lets a read set send several requests before the first response arrives, which makes it faster on a connection with a delay. It defaults to 1. See [#414](https://github.com/stepfunc/rodbus/issues/414).
* :star: Bindings: `WriteResult` has a value for a write that failed, `failure_init`, which the client receives as `SERVER_DEVICE_FAILURE`. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :star: `BadIpv4Wildcard` implements `Display` and `std::error::Error`. See [#458](https://github.com/stepfunc/rodbus/pull/458).
* :bug: A TLS server with an authorization handler no longer refuses a client certificate that TLS verification accepted because of fields the role doesn't depend on, such as a subjectAltName with an otherName or a directoryName. See [#435](https://github.com/stepfunc/rodbus/pull/435).
* :bug: TLS clients and servers no longer leave part of a request or reply unsent when the connection's send buffer is full, which stalled the exchange until the next write. See [#436](https://github.com/stepfunc/rodbus/pull/436).
* :bug: An RTU client drops what it already received of a late response when it writes the next request. It could complete that request with the late response's values. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :bug: An RTU server on a line with other devices skips their answers. It read them as requests, so it could miss a request that followed one, or run a write whose bytes were part of one. Affects 1.6.0. See [#479](https://github.com/stepfunc/rodbus/pull/479).
* :bug: `ServerTask::run` for a TCP or TLS server waits for its sessions to end. It could return while a handler was still running on another thread. See [#443](https://github.com/stepfunc/rodbus/pull/443).
* :bug: A client request made just as the connection completes is sent. It could fail with `NoConnection`. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bug: A client request no longer hangs when the runtime of the client's task is shut down as it is made. It fails with `Shutdown`. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bug: A `HostAddr` made from a `SocketAddr` keeps an IPv6 address's scope, so a client can connect to a link-local address. See [#494](https://github.com/stepfunc/rodbus/pull/494).
* :bug: In the bindings, using a client or a server from several threads or callbacks at once no longer breaks Rust's aliasing rules, which was undefined behavior. No failure from it is known. See [#471](https://github.com/stepfunc/rodbus/pull/471).
* :bug: However a client's session ends, its connection or port is closed before the callback of the request in progress runs. In the bindings, a slow callback held it open. See [#463](https://github.com/stepfunc/rodbus/pull/463).
* :bug: Bindings: enabling or disabling a client no longer fails when its request queue is full or after a shutdown. See [#402](https://github.com/stepfunc/rodbus/issues/402).
* :bug: Bindings: shutting down the runtime from a callback fails with `RUNTIME_CANNOT_BLOCK_WITHIN_ASYNC` instead of aborting the process, and creating a client or server on a runtime that was shut down fails with `RUNTIME_DESTROYED`. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bug: Java strings with characters outside the Basic Multilingual Plane, such as emoji, reach the library as they are. One with a NUL character or an unpaired surrogate throws `IllegalArgumentException`. See [#424](https://github.com/stepfunc/rodbus/issues/424).
* :bug: Bindings: creating a server that can't bind its port no longer empties the device map. A retry with the same map created a server that answered nothing. See [#496](https://github.com/stepfunc/rodbus/pull/496).
* :wrench: A TCP or TLS client's transaction ids start at 0 on each connection instead of counting on from the last one. See [#440](https://github.com/stepfunc/rodbus/pull/440).
* :wrench: A client's logs name its endpoint as `host:port`, with an IPv6 address in brackets, in its span and in `HostAddr`'s `Display`. Disabling or shutting down a client no longer logs warnings. A TLS client logs that it connected once the handshake is done, and logs a handshake that times out once, at the level of any other failed attempt, instead of as a warning. See [#459](https://github.com/stepfunc/rodbus/pull/459).
* :wrench: A client logs an exception response at the Info level when application decoding is on, instead of always at Debug. Frame decoding shows the PDU of a frame that is sent, as it does for one that is received, instead of the whole frame. See [#484](https://github.com/stepfunc/rodbus/pull/484).
* :wrench: A client reads registers with fewer instructions, and so does an application that collects a `RegisterIterator`. See [#502](https://github.com/stepfunc/rodbus/pull/502).
* :wrench: A client or server session listens for a stop once, instead of for each wait and write, so a request over TCP takes about 10% fewer instructions, client and server together. A server session also looks for a stop before it handles each request it has read. See [#503](https://github.com/stepfunc/rodbus/pull/503).
* :wrench: `default_retry_strategy()` waits at most 10 seconds between attempts instead of 60. `RtuServer` uses it too. The bindings' default was already 10 seconds. See [#442](https://github.com/stepfunc/rodbus/pull/442).
* :wrench: The log line that ends a client's or a server's session gives the whole I/O error, such as a TLS alert that refuses the client's certificate, instead of only its kind. A failed TLS handshake no longer repeats the client's endpoint, which its span names. See [#489](https://github.com/stepfunc/rodbus/pull/489).
* :wrench: A server logs a client that closes its connection normally as `session ended`, at the Info level, instead of warning of a `session error`. A connection reset is still a warning. The errors logged for a request that can't be parsed no longer call it a response. See [#504](https://github.com/stepfunc/rodbus/pull/504).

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
