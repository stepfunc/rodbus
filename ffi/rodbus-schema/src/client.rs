// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use oo_bindgen::model::*;

use crate::common::{CA_CERT_PATH, CommonDefinitions, TLS_FACTORY_ERRORS};

/// What each function that creates a client says about the state it starts in
const CREATED_DISABLED: &str = "The client is disabled until {class:client.enable()} is called. Requests made before that fail with {enum:request_error.no_connection}, but one that is still queued at that call can be sent instead.";

const CONNECTION_LISTENER: &str = "Listener that is told each state of the connection, starting with {enum:client_state.disabled}. It can be called before this call returns. A call that fails uses it up too.";

/// What the documentation of a configuration that any number of clients can use ends with
const REUSABLE_CONFIG: &str = "It can be used for any number of clients. Each one copies it, so later changes don't affect that client. Use it from one thread at a time.";

pub(crate) fn build(lib: &mut LibraryBuilder, common: &CommonDefinitions) -> BackTraced<()> {
    let client = lib.declare_class("client")?;

    let tcp_client_config = build_tcp_client_config(lib, common)?;
    let rtu_client_config = build_rtu_client_config(lib, common)?;
    let tls_client_config = build_tls_client_config(lib, common)?;
    let client_state_listener = define_tcp_client_state_listener(lib)?;
    let port_state_listener = define_port_state_listener(lib)?;

    let create_tcp_fn = lib
        .define_function("client_create_tcp")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "Runtime on which to run the client",
        )?
        .param(
            "config",
            tcp_client_config.declaration(),
            "Configuration of the client, which is copied",
        )?
        .param(
            "listener",
            client_state_listener.clone(),
            CONNECTION_LISTENER,
        )?
        .returns(client.clone(), "The client")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a TCP client").details(CREATED_DISABLED))?
        .build_static("create_tcp")?;

    let create_tls_fn = lib
        .define_function("client_create_tls")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "Runtime on which to run the client",
        )?
        .param(
            "config",
            tcp_client_config.declaration(),
            "Configuration of the client, which is copied",
        )?
        .param(
            "tls_config",
            tls_client_config.declaration(),
            "TLS configuration of the client, which is copied",
        )?
        .param("listener", client_state_listener, CONNECTION_LISTENER)?
        .returns(client.clone(), "The client")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a TLS client").details(CREATED_DISABLED))?
        .build_static("create_tls")?;

    let create_rtu_fn = lib
        .define_function("client_create_rtu")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "Runtime on which to run the client",
        )?
        .param(
            "config",
            rtu_client_config.declaration(),
            "Configuration of the client, which is copied",
        )?
        .param(
            "listener",
            port_state_listener,
            "Listener that is told each state of the serial port, starting with {enum:port_state.disabled}. It can be called before this call returns. A call that fails uses it up too.",
        )?
        .returns(client.clone(), "The client")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create an RTU client").details(CREATED_DISABLED))?
        .build_static("create_rtu")?;

    let destroy_fn = lib.define_destructor(
        client.clone(),
        doc("Shut down the client, as {class:client.shutdown()} does, and free it")
            .details("This must be the last call on the object."),
    )?;

    let bit_read_callback = build_bit_read_callback(lib, common)?;
    let register_read_callback = build_register_read_callback(lib, common)?;
    let write_callback = build_write_callback(lib, common)?;

    let read_coils_method = build_async_read_method(
        "read_coils",
        lib,
        common,
        client.clone(),
        bit_read_callback.clone(),
        "Start an asynchronous request to read coils",
    )?;

    let read_discrete_inputs_method = build_async_read_method(
        "read_discrete_inputs",
        lib,
        common,
        client.clone(),
        bit_read_callback,
        "Start an asynchronous request to read discrete inputs",
    )?;

    let read_holding_registers_method = build_async_read_method(
        "read_holding_registers",
        lib,
        common,
        client.clone(),
        register_read_callback.clone(),
        "Start an asynchronous request to read holding registers",
    )?;

    let read_input_registers_method = build_async_read_method(
        "read_input_registers",
        lib,
        common,
        client.clone(),
        register_read_callback,
        "Start an asynchronous request to read input registers",
    )?;

    let write_single_coil_method = build_async_write_single_method(
        "write_single_coil",
        lib,
        common,
        client.clone(),
        write_callback.clone(),
        common.bit_value.clone(),
        "Write a single coil",
    )?;

    let write_single_register_method = build_async_write_single_method(
        "write_single_register",
        lib,
        common,
        client.clone(),
        write_callback.clone(),
        common.register_value.clone(),
        "Write a single register",
    )?;

    let list_of_bits = lib.define_collection("bit_list", Primitive::Bool, true)?;
    let write_multiple_coils_method = build_async_write_multiple_method(
        "write_multiple_coils",
        lib,
        common,
        client.clone(),
        write_callback.clone(),
        list_of_bits,
        "Write multiple coils",
    )?;

    let list_of_registers = lib.define_collection("register_list", Primitive::U16, true)?;
    let write_multiple_registers_method = build_async_write_multiple_method(
        "write_multiple_registers",
        lib,
        common,
        client.clone(),
        write_callback,
        list_of_registers,
        "Write multiple registers",
    )?;

    let set_decode_level_fn = lib
        .define_method("set_decode_level", client.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .doc(doc("Set the decoding level of the client").details("The client takes it at its next step. The call doesn't wait for that, and has no effect once the client has shut down."))?
        .build()?;

    let enable_fn = lib
        .define_method("enable", client.clone())?
        .doc(
            doc("Enable the client, which then connects or opens its serial port").details(
                "The call doesn't wait for that, and has no effect once the client has shut down.",
            ),
        )?
        .build()?;

    let disable_fn = lib
        .define_method("disable", client.clone())?
        .doc(doc("Disable the client, which closes its connection or serial port").details("Requests that are queued or waiting for a response fail with {enum:request_error.no_connection}. The call has no effect once the client has shut down."))?
        .build()?;

    let shutdown_fn = lib
        .define_method("shutdown", client.clone())?
        .doc(doc("Shut down the client")
            .details("Requests still queued or waiting for a response fail with {enum:request_error.shutdown}, and later ones are refused with {enum:param_error.shutdown}. The other methods have no effect afterwards. The call doesn't wait for the client to stop, so a callback may still run after it returns. Calling it again does nothing.")
            .details("Shutting down doesn't free the object."))?
        .build()?;

    lib.define_class(&client)?
        .static_method(create_tcp_fn)?
        .static_method(create_tls_fn)?
        .static_method(create_rtu_fn)?
        // enable/disable
        .method(enable_fn)?
        .method(disable_fn)?
        // setting methods
        .method(set_decode_level_fn)?
        // read methods
        .async_method(read_coils_method)?
        .async_method(read_discrete_inputs_method)?
        .async_method(read_holding_registers_method)?
        .async_method(read_input_registers_method)?
        // write methods
        .async_method(write_single_coil_method)?
        .async_method(write_single_register_method)?
        .async_method(write_multiple_coils_method)?
        .async_method(write_multiple_registers_method)?
        // destructor
        .destructor(destroy_fn)?
        .method(shutdown_fn)?
        .doc(
            doc("Handle to a running client, which makes requests over TCP, TLS or a serial port")
                .details("The client runs on a background task until {class:client.shutdown()} is called or this object is destroyed.")
                .details("Its methods may be called from several threads at once."),
        )?
        .build()?;

    Ok(())
}

fn build_tcp_client_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let config = lib.declare_class("tcp_client_config")?;

    let constructor = lib
        .define_constructor(config.clone())?
        .param(
            "host",
            StringType,
            "IP address (v4/v6) or host name of the server, without the port. An IPv6 address has no brackets.",
        )?
        .param("port", Primitive::U16, "Port of the server")?
        .fails_with(common.error_type.clone())?
        .doc("Create a configuration with the default of every option")?
        .build()?;

    let destructor = lib.define_destructor(config.clone(), "Destroy the configuration")?;

    let set_max_queued_requests = define_set_max_queued_requests(lib, &config)?;
    let set_retry_strategy = define_set_retry_strategy(
        lib,
        common,
        &config,
        "Set how long to wait before reconnecting after a connection attempt or a connection fails (default: 1 second, doubling up to 10 seconds)",
    )?;
    let set_decode_level = define_set_decode_level(lib, common, &config)?;

    let set_connect_timeout = lib
        .define_method("set_connect_timeout", config.clone())?
        .param(
            "timeout",
            DurationType::Milliseconds,
            "Time to wait for the connection. Zero, or anything below 1 millisecond, restores the default.",
        )?
        .doc(doc("Set how long to wait for the server to accept a TCP connection (default: the operating system's limit, which can be minutes)")
            .details("A host name that resolves to several addresses gives each of them this long. The time to look up the name isn't included, nor is the TLS handshake, which has a limit of its own. The operating system can give up sooner, by its own limit."))?
        .build()?;

    let set_no_delay = lib
        .define_method("set_no_delay", config.clone())?
        .param("value", Primitive::Bool, "Whether TCP_NODELAY is set")?
        .doc(doc("Set TCP_NODELAY on each connection (default: true)")
            .details("True disables Nagle's algorithm, so the operating system sends each request as soon as it is written, which suits Modbus. False lets it combine small writes, which can delay requests."))?
        .build()?;

    let set_max_response_timeouts = lib
        .define_method("set_max_response_timeouts", config.clone())?
        .param(
            "max",
            Primitive::U16,
            "Number of consecutive response timeouts. Zero restores the default.",
        )?
        .doc(doc("Set how many consecutive response timeouts make the client reconnect (default: no limit)")
            .details("This detects a dead connection, where the server stops responding but the connection isn't closed. The count starts at zero on each new connection, and resets whenever a request ends other than by a response timeout, including with an exception or a malformed response."))?
        .build()?;

    let channel_logging_mode = lib
        .define_enum("channel_logging_mode")?
        .push(
            "verbose",
            "Log each failed attempt at the warn level, with its cause",
        )?
        .push(
            "state_changes",
            "Log each failed attempt at the debug level. The reason that a server can't be reached is then logged only at that level, and the listener isn't told it.",
        )?
        .doc(doc("How a client logs its failed connection attempts")
            .details("A new connection is logged at the info level, and a lost one at the warn level, in both modes."))?
        .build()?;

    let set_channel_logging = lib
        .define_method("set_channel_logging", config.clone())?
        .param("mode", channel_logging_mode, "Logging mode")?
        .doc("Set how the client logs its failed connection attempts (default: {enum:channel_logging_mode.verbose})")?
        .build()?;

    let config = lib
        .define_class(&config)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(set_max_queued_requests)?
        .method(set_retry_strategy)?
        .method(set_decode_level)?
        .method(set_connect_timeout)?
        .method(set_no_delay)?
        .method(set_max_response_timeouts)?
        .method(set_channel_logging)?
        .doc(doc("Configuration of a TCP or TLS client").details(REUSABLE_CONFIG))?
        .build()?;

    Ok(config)
}

fn build_rtu_client_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let config = lib.declare_class("rtu_client_config")?;

    let constructor = lib
        .define_constructor(config.clone())?
        .param(
            "path",
            StringType,
            "Path to the serial device. Generally /dev/ttyS0 on Linux and COM1 on Windows.",
        )?
        .param(
            "serial_settings",
            common.serial_settings.clone(),
            "Serial port settings",
        )?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a configuration with the default of every option").details(
            "Fails with {enum:param_error.no_support} if the library was built without serial support.",
        ))?
        .build()?;

    let destructor = lib.define_destructor(config.clone(), "Destroy the configuration")?;

    let set_max_queued_requests = define_set_max_queued_requests(lib, &config)?;
    let set_retry_strategy = define_set_retry_strategy(
        lib,
        common,
        &config,
        "Set how long to wait before reopening the serial port after it can't be opened or fails (default: 1 second, doubling up to 10 seconds)",
    )?;
    let set_decode_level = define_set_decode_level(lib, common, &config)?;

    let config = lib
        .define_class(&config)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(set_max_queued_requests)?
        .method(set_retry_strategy)?
        .method(set_decode_level)?
        .doc(doc("Configuration of an RTU client").details("Each client copies it, so later changes don't affect that client. Use it from one thread at a time."))?
        .build()?;

    Ok(config)
}

fn define_set_max_queued_requests(
    lib: &mut LibraryBuilder,
    config: &ClassDeclarationHandle,
) -> BackTraced<Method<Unvalidated>> {
    let method = lib
        .define_method("set_max_queued_requests", config.clone())?
        .param(
            "max",
            Primitive::U16,
            "Number of requests. Zero is treated as one.",
        )?
        .doc(doc("Set the maximum number of queued requests (default: 16)").details("The client handles one request at a time. One made while the queue is full is refused with {enum:param_error.too_many_requests}."))?
        .build()?;

    Ok(method)
}

fn define_set_retry_strategy(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    config: &ClassDeclarationHandle,
    docs: &str,
) -> BackTraced<Method<Unvalidated>> {
    let method = lib
        .define_method("set_retry_strategy", config.clone())?
        .param(
            "strategy",
            common.retry_strategy.clone(),
            "Delays between attempts",
        )?
        .doc(docs)?
        .build()?;

    Ok(method)
}

fn define_set_decode_level(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    config: &ClassDeclarationHandle,
) -> BackTraced<Method<Unvalidated>> {
    let method = lib
        .define_method("set_decode_level", config.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .doc("Set the decoding level that a client starts with, which {class:client.set_decode_level()} changes later (default: nothing)")?
        .build()?;

    Ok(method)
}

/// When calls of a listener can overlap
const LISTENER_CALLS: &str = "A client calls it for one change at a time. Calls overlap only if one object listens to several clients.";

fn define_port_state_listener(lib: &mut LibraryBuilder) -> BackTraced<AsynchronousInterface> {
    let port_state = lib
        .define_enum("port_state")?
        .push("disabled", "Disabled until enabled")?
        .push("wait", "Waiting to perform an open retry")?
        .push("open", "Port is open")?
        .push("shutdown", "Task has been shut down")?
        .doc(
            doc("State of the serial port.")
                .details("Used by the {interface:port_state_listener}."),
        )?
        .build()?;

    let port_state_listener = lib
        .define_interface(
            "port_state_listener",
            doc("Callback interface for receiving updates about the state of a serial port")
                .details(LISTENER_CALLS),
        )?
        .begin_callback("on_change", "Invoked when the serial port changes state")?
        .param("state", port_state, "New state of the port")?
        .end_callback()?
        .build_async()?;

    Ok(port_state_listener)
}

fn define_tcp_client_state_listener(lib: &mut LibraryBuilder) -> BackTraced<AsynchronousInterface> {
    let client_state_enum = lib
        .define_enum("client_state")?
        .push("disabled", "Client is disabled and idle until enabled")?
        .push(
            "connecting",
            "Client is trying to establish a connection to the remote device",
        )?
        .push("connected", "Client is connected to the remote device")?
        .push(
            "wait_after_failed_connect",
            "Failed to establish a connection, waiting before retrying",
        )?
        .push(
            "wait_after_disconnect",
            "Client was disconnected, waiting before retrying",
        )?
        .push("shutdown", "Client is shutting down")?
        .doc(
            doc("State of the client connection.")
                .details("Used by the {interface:client_state_listener}."),
        )?
        .build()?;

    let listener = lib
        .define_interface(
            "client_state_listener",
            doc("Callback interface for receiving updates about the state of a TCP or TLS connection").details(LISTENER_CALLS),
        )?
        .begin_callback("on_change", "Called when the client state changed")?
        .param("state", client_state_enum, "New state")?
        .end_callback()?
        .build_async()?;

    Ok(listener)
}

/// What every request method says about a request it refuses
const REFUSED_REQUEST: &str =
    "If this call itself fails, the request isn't sent, and no other result is reported for it.";

fn build_async_read_method(
    name: &str,
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    client: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, client, callback)?
        .param(
            "param",
            common.request_param.clone(),
            "Parameters for the request",
        )?
        .param(
            "range",
            common.address_range.clone(),
            "Range of addresses to read",
        )?
        .fails_with(common.error_type.clone())?
        .doc(doc(docs).details(REFUSED_REQUEST))?
        .build()?;

    Ok(method)
}

fn build_async_write_single_method(
    name: &str,
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    client: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    write_type: UniversalStructHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, client, callback)?
        .param(
            "param",
            common.request_param.clone(),
            "Parameters for the request",
        )?
        .param("value", write_type, "Address and value to write")?
        .fails_with(common.error_type.clone())?
        .doc(doc(docs).details(REFUSED_REQUEST))?
        .build()?;

    Ok(method)
}

fn build_async_write_multiple_method(
    name: &str,
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    client: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    list_type: CollectionHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, client, callback)?
        .param(
            "param",
            common.request_param.clone(),
            "Parameters for the request",
        )?
        .param("start", Primitive::U16, "Starting address")?
        .param("items", list_type, "List of items to write")?
        .fails_with(common.error_type.clone())?
        .doc(doc(docs).details(REFUSED_REQUEST))?
        .build()?;

    Ok(method)
}

fn build_bit_read_callback(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<FutureInterfaceHandle> {
    let future = lib.define_future_interface(
        "bit_read_callback",
        doc("Callbacks received when reading coils or discrete inputs").details("On success, the iterator yields exactly the requested number of values in ascending, contiguous address order, beginning at the start of the requested {struct:address_range}. A response containing too few or too many values fails the request."),
        common.bit_iterator.clone(),
        "Iterator over the values read from the server, in ascending address order",
        common.error_info.clone(),
    )?;

    Ok(future)
}

fn build_register_read_callback(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<FutureInterfaceHandle> {
    let future = lib.define_future_interface(
        "register_read_callback",
        doc("Callbacks received when reading holding or input registers").details("On success, the iterator yields exactly the requested number of values in ascending, contiguous address order, beginning at the start of the requested {struct:address_range}. A response containing too few or too many values fails the request."),
        common.register_iterator.clone(),
        "Iterator over the values read from the server, in ascending address order",
        common.error_info.clone(),
    )?;

    Ok(future)
}

fn build_write_callback(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<FutureInterfaceHandle> {
    let future = lib.define_future_interface(
        "write_callback",
        "Callback methods received from asynchronous write operations",
        common.nothing.clone(),
        "response",
        common.error_info.clone(),
    )?;

    Ok(future)
}

fn build_tls_client_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let config = lib.declare_class("tls_client_config")?;

    let trust_ca = lib
        .define_function("tls_client_config_trust_ca")?
        .param(
            "server_name",
            StringType,
            "DNS name or IP address of the server",
        )?
        .param("ca_cert_path", StringType, CA_CERT_PATH)?
        .param(
            "identity",
            common.tls_identity_files.clone(),
            "The client's certificate and private key",
        )?
        .param(
            "min_version",
            common.min_tls_version.clone(),
            "Minimum TLS version the client accepts",
        )?
        .returns(config.clone(), "The configuration")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Trust servers whose certificate a certificate authority (CA) issued for a server name")
            .details("The server's certificate must chain to one of the trusted certificates, directly or through intermediate certificates that the server presents.")
            .details("The server name must match an entry in the SAN extension of the server's certificate. An entry for a DNS name can have a wildcard. If the certificate has no SAN extension, a DNS name must match its Common Name exactly, and an IP address is rejected.")
            .details("Fails with {enum:param_error.invalid_server_name} if the name is neither a DNS name nor an IP address.")
            .details(TLS_FACTORY_ERRORS))?
        .build_static("trust_ca")?;

    let trust_ca_any_name = lib
        .define_function("tls_client_config_trust_ca_any_name")?
        .param("ca_cert_path", StringType, CA_CERT_PATH)?
        .param(
            "identity",
            common.tls_identity_files.clone(),
            "The client's certificate and private key",
        )?
        .param(
            "min_version",
            common.min_tls_version.clone(),
            "Minimum TLS version the client accepts",
        )?
        .returns(config.clone(), "The configuration")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Trust any server whose certificate a certificate authority (CA) issued, whatever its name")
            .details("The server's certificate is checked as in {class:tls_client_config.trust_ca()}, except for its name. A client of several servers is better off with one configuration for each name.")
            .details(TLS_FACTORY_ERRORS))?
        .build_static("trust_ca_any_name")?;

    let pin_certificate = lib
        .define_function("tls_client_config_pin_certificate")?
        .param(
            "server_cert_path",
            StringType,
            "Path to the server's PEM-encoded certificate, the only one in the file",
        )?
        .param(
            "identity",
            common.tls_identity_files.clone(),
            "The client's certificate and private key",
        )?
        .param(
            "min_version",
            common.min_tls_version.clone(),
            "Minimum TLS version the client accepts",
        )?
        .returns(config.clone(), "The configuration")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Accept only one exact server certificate, commonly used with self-signed certificates")
            .details("The server must present a single certificate, which is a byte-for-byte match with the one in the file and currently valid. The client doesn't check the server's name.")
            .details(TLS_FACTORY_ERRORS))?
        .build_static("pin_certificate")?;

    let destructor = lib.define_destructor(
        config.clone(),
        doc("Destroy the configuration").details("This must be the last call on the object."),
    )?;

    let config = lib
        .define_class(&config)?
        .static_method(trust_ca)?
        .static_method(trust_ca_any_name)?
        .static_method(pin_certificate)?
        .destructor(destructor)?
        .doc(
            doc("TLS configuration of a client, which says which servers it trusts")
                .details("It never changes. It can be used for any number of clients, and from several threads at once."),
        )?
        .build()?;

    Ok(config)
}
