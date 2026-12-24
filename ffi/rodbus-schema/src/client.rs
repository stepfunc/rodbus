// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use oo_bindgen::model::*;

use crate::common::CommonDefinitions;

pub(crate) fn build(lib: &mut LibraryBuilder, common: &CommonDefinitions) -> BackTraced<()> {
    let channel = lib.declare_class("client_channel")?;

    let tls_client_config = build_tls_client_config(lib, common)?;
    let client_state_listener = define_tcp_client_state_listener(lib)?;
    let port_state_listener = define_port_state_listener(lib)?;

    let tcp_client_create_fn = lib
        .define_function("client_channel_create_tcp")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "Runtime on which to create the channel",
        )?
        .param(
            "host",
            StringType,
            "IP (v4/v6) or host name remote endpoint",
        )?
        .param("port", Primitive::U16, "remote port")?
        .param(
            "max_queued_requests",
            Primitive::U16,
            "Maximum number of requests to queue before failing the next request (0 is treated as 1)",
        )?
        .param(
            "retry_strategy",
            common.retry_strategy.clone(),
            "Reconnection timing strategy",
        )?
        .param(
            "decode_level",
            common.decode_level.clone(),
            "Decode levels for this client",
        )?
        .param(
            "listener",
            client_state_listener.clone(),
            "TCP connection listener used to receive updates on the status of the channel",
        )?
        .returns(channel.clone(), "Pointer to the created channel")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a new TCP channel instance").details("The channel is created disabled: it doesn't connect until {class:client_channel.enable()} is called, and requests made before that fail with {enum:request_error.no_connection}. One that is still queued at that call can be sent instead."))?
        .build_static("create_tcp")?;

    let rtu_client_create_fn = lib
        .define_function("client_channel_create_rtu")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "runtime on which to create the channel",
        )?
        .param(
            "path",
            StringType,
            "Path to the serial device. Generally /dev/ttyS0 on Linux and COM1 on Windows.",
        )?
        .param(
            "serial_params",
            common.serial_port_settings.clone(),
            "Serial port settings",
        )?
        .param(
            "max_queued_requests",
            Primitive::U16,
            "Maximum number of requests to queue before failing the next request (0 is treated as 1)",
        )?
        .param(
            "retry_strategy",
            common.retry_strategy.clone(),
            "Strategy which controls how long to wait between attempts to open the serial port after failures",
        )?
        .param(
            "decode_level",
            common.decode_level.clone(),
            "Decode levels for this client",
        )?
        .param(
            "listener",
            port_state_listener,
            "Listener used to receive updates on the status of the serial port",
        )?
        .returns(channel.clone(), "Pointer to the created channel")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a new RTU channel instance").details("The channel is created disabled: it doesn't open the serial port until {class:client_channel.enable()} is called, and requests made before that fail with {enum:request_error.no_connection}. One that is still queued at that call can be sent instead."))?
        .build_static("create_rtu")?;

    let tls_client_create_fn = lib
        .define_function("client_channel_create_tls")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "Runtime on which to create the channel",
        )?
        .param(
            "host",
            StringType,
            "IP (v4/v6) or host name remote endpoint",
        )?
        .param("port", Primitive::U16, "remote port")?
        .param(
            "max_queued_requests",
            Primitive::U16,
            "Maximum number of requests to queue before failing the next request (0 is treated as 1)",
        )?
        .param(
            "retry_strategy",
            common.retry_strategy.clone(),
            "Reconnection timing strategy",
        )?
        .param("tls_config", tls_client_config, "TLS client configuration")?
        .param(
            "decode_level",
            common.decode_level.clone(),
            "Decode levels for this client",
        )?
        .param(
            "listener",
            client_state_listener,
            "TCP connection listener used to receive updates on the status of the channel",
        )?
        .returns(
            channel.clone(),
            "Pointer to the created channel or {null} if an error occurred",
        )?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a new TLS channel instance").details("The channel is created disabled: it doesn't connect until {class:client_channel.enable()} is called, and requests made before that fail with {enum:request_error.no_connection}. One that is still queued at that call can be sent instead."))?
        .build_static("create_tls")?;

    let destroy_channel_fn = lib.define_destructor(
        channel.clone(),
        "Shut down the channel, as {class:client_channel.shutdown()} does, and free it",
    )?;

    let bit_read_callback = build_bit_read_callback(lib, common)?;
    let register_read_callback = build_register_read_callback(lib, common)?;
    let write_callback = build_write_callback(lib, common)?;

    let read_coils_method = build_async_read_method(
        "read_coils",
        lib,
        common,
        channel.clone(),
        bit_read_callback.clone(),
        "Start an asynchronous request to read coils",
    )?;

    let read_discrete_inputs_method = build_async_read_method(
        "read_discrete_inputs",
        lib,
        common,
        channel.clone(),
        bit_read_callback,
        "Start an asynchronous request to read discrete inputs",
    )?;

    let read_holding_registers_method = build_async_read_method(
        "read_holding_registers",
        lib,
        common,
        channel.clone(),
        register_read_callback.clone(),
        "Start an asynchronous request to read holding registers",
    )?;

    let read_input_registers_method = build_async_read_method(
        "read_input_registers",
        lib,
        common,
        channel.clone(),
        register_read_callback,
        "Start an asynchronous request to read input registers",
    )?;

    let write_single_coil_method = build_async_write_single_method(
        "write_single_coil",
        lib,
        common,
        channel.clone(),
        write_callback.clone(),
        common.bit_value.clone(),
        "Write a single coil",
    )?;

    let write_single_register_method = build_async_write_single_method(
        "write_single_register",
        lib,
        common,
        channel.clone(),
        write_callback.clone(),
        common.register_value.clone(),
        "Write a single register",
    )?;

    let list_of_bits = lib.define_collection("bit_list", Primitive::Bool, true)?;
    let write_multiple_coils_method = build_async_write_multiple_method(
        "write_multiple_coils",
        lib,
        common,
        channel.clone(),
        write_callback.clone(),
        list_of_bits,
        "Write multiple coils",
    )?;

    let list_of_registers = lib.define_collection("register_list", Primitive::U16, true)?;
    let write_multiple_registers_method = build_async_write_multiple_method(
        "write_multiple_registers",
        lib,
        common,
        channel.clone(),
        write_callback,
        list_of_registers,
        "Write multiple registers",
    )?;

    let set_decode_level_fn = lib
        .define_method("set_decode_level", channel.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Set the decoding level for the channel").details("The channel takes it at its next step. The call doesn't wait for that, and has no effect once the channel has shut down."))?
        .build()?;

    let enable_fn = lib
        .define_method("enable", channel.clone())?
        .fails_with(common.error_type.clone())?
        .doc("Enable channel communications")?
        .build()?;

    let disable_fn = lib
        .define_method("disable", channel.clone())?
        .fails_with(common.error_type.clone())?
        .doc("Disable channel communications")?
        .build()?;

    let shutdown_fn = lib
        .define_method("shutdown", channel.clone())?
        .doc(doc("Shut down the channel")
            .details("Requests still queued or waiting for a response fail with {enum:request_error.shutdown}, and later ones are refused with {enum:param_error.shutdown}. The other methods have no effect afterwards. The call doesn't wait for the channel to stop, so a callback may still run after it returns. Calling it again does nothing.")
            .details("Shutting down doesn't free the object."))?
        .build()?;

    lib.define_class(&channel)?
        // abstract factory methods
        .static_method(tcp_client_create_fn)?
        .static_method(rtu_client_create_fn)?
        .static_method(tls_client_create_fn)?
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
        .destructor(destroy_channel_fn)?
        .method(shutdown_fn)?
        .doc(
            doc("Abstract representation of a client communication channel.")
                .details("The underlying channel may be TCP, TLS, or serial."),
        )?
        .build()?;

    Ok(())
}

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
            "Callback interface for receiving updates about the state of a serial port",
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
            "Callback for monitoring the state of a TCP/TLS connection state",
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
    channel: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, channel, callback)?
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
    channel: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    write_type: UniversalStructHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, channel, callback)?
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
    channel: ClassDeclarationHandle,
    callback: FutureInterfaceHandle,
    list_type: CollectionHandle,
    docs: &str,
) -> BackTraced<FutureMethodHandle> {
    let method = lib
        .define_future_method(name, channel, callback)?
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
) -> BackTraced<FunctionArgStructHandle> {
    let min_tls_version_field = Name::create("min_tls_version")?;
    let certificate_mode_field = Name::create("certificate_mode")?;
    let allow_server_name_wildcard = Name::create("allow_server_name_wildcard")?;

    let tls_client_config = lib.declare_function_argument_struct("tls_client_config")?;
    let tls_client_config = lib.define_function_argument_struct(tls_client_config)?
        .add("dns_name", StringType, "Name expected to be in the presented certificate (only in {enum:certificate_mode.authority_based})")?
        .add(
            "peer_cert_path",
            StringType,
            "Path to the PEM-encoded trusted CA certificate(s) in {enum:certificate_mode.authority_based} mode, or to the peer's own certificate in {enum:certificate_mode.self_signed} mode",
        )?
        .add(
            "local_cert_path",
            StringType,
            "Path to the PEM-encoded local certificate",
        )?
        .add(
            "private_key_path",
            StringType,
            "Path to the PEM-encoded private key",
        )?
        .add(
            "password",
            StringType,
            doc("Optional password if the private key file is encrypted").details("Only PKCS#8 encrypted files are supported.").details("Pass empty string if the file is not encrypted.")
        )?
        .add(
            &min_tls_version_field,
            common.min_tls_version.clone(),
            "Minimum TLS version allowed",
        )?
        .add(&certificate_mode_field, common.certificate_mode.clone(), "Certificate validation mode")?
        .add(allow_server_name_wildcard.clone(), Primitive::Bool, "If set to true, a '*' may be used for {struct:tls_client_config.dns_name} to bypass server name validation")?
        .doc("TLS client configuration")?
        .end_fields()?
        .begin_initializer("init", InitializerType::Normal, "Initialize a TLS client configuration")?
        .default_variant(&min_tls_version_field, "v12")?
        .default_variant(&certificate_mode_field, "authority_based")?
        .default(&allow_server_name_wildcard, false)?
        .end_initializer()?
        .build()?;

    Ok(tls_client_config)
}
