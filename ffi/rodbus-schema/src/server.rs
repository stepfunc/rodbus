// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::common::{CommonDefinitions, CA_CERT_PATH, TLS_FACTORY_ERRORS};

use oo_bindgen::model::*;

pub(crate) fn build(lib: &mut LibraryBuilder, common: &CommonDefinitions) -> BackTraced<()> {
    let _server = build_server(lib, common)?;
    Ok(())
}

pub(crate) fn build_server(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let database = build_database_class(lib, common)?;

    let db_update_callback = lib
        .define_interface(
            "database_callback",
            "Callback used to access the internal database while it is locked",
        )?
        .begin_callback("callback", "callback function")?
        .param(
            "database",
            database.declaration(),
            "Database on which to perform updates",
        )?
        .enable_functional_transform()
        .end_callback()?
        .build_sync()?;

    let handler_map = build_handler_map(
        lib,
        &database.declaration(),
        db_update_callback.clone(),
        common,
    )?;
    let tls_server_config = build_tls_server_config(lib, common)?;
    let authorization_handler = build_authorization_handler(lib, common)?;
    let address_filter = define_address_filter(lib, common)?;

    let server = lib.declare_class("server")?;

    let address_doc = "Local IP (v4/v6) address. Accepts '0.0.0.0' (all adapters), '127.0.0.1' (localhost), or the address of a particular network adapter";
    let port_doc = "Port on which to listen";

    let tcp_constructor = lib
        .define_function("server_create_tcp")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "runtime on which to spawn the server",
        )?
        .param("address", StringType, address_doc)?
        .param("port", Primitive::U16, port_doc)?
        .param("filter", address_filter.declaration(), "Filter used to limit which IP address(es) can connect")?
        .param("max_sessions", Primitive::U16, "Maximum number of concurrent sessions. When a new connection would exceed it, the oldest session is closed. Zero is treated as one.")?
        .param(
            "endpoints",
            handler_map.declaration(),
            "Map of endpoints, which is emptied once the server is created",
        )?
        .param("decode_level", common.decode_level.clone(), "Decode levels for this server")?
        .returns(server.clone(), "TCP server instance")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Launch a TCP server.")
            .details("Recommended port for Modbus is 502.")
            .details("When the maximum number of concurrent sessions is reached, the oldest session is closed."))?
            .build_static("create_tcp")?;

    let rtu_constructor = lib
        .define_function("server_create_rtu")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "runtime on which to spawn the server",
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
            "retry",
            common.retry_strategy.clone(),
            "Parameters that control How long to wait before re-opening the serial port",
        )?
        .param(
            "endpoints",
            handler_map.declaration(),
            "map of endpoints, which is emptied once the server is created",
        )?
        .param(
            "decode_level",
            common.decode_level.clone(),
            "Decode levels for this server",
        )?
        .returns(server.clone(), "RTU server instance")?
        .fails_with(common.error_type.clone())?
        .doc("Launch a RTU server.")?
        .build_static("create_rtu")?;

    let tls_constructor_with_authz = lib
        .define_function("server_create_tls_with_authz")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "runtime on which to spawn the server",
        )?
        .param("address", StringType, address_doc)?
        .param("port", Primitive::U16, port_doc)?
        .param("filter", address_filter.declaration(), "Filter used to limit which IP address(es) can connect")?
        .param("max_sessions", Primitive::U16, "Maximum number of concurrent sessions. A connection becomes a session once its TLS handshake completes; if that exceeds the maximum, the oldest session is closed. The server runs up to 16 TLS handshakes at once, each limited to 5 seconds, and closes a new connection while 16 are running. Zero is treated as one.")?
        .param(
            "endpoints",
            handler_map.declaration(),
            "map of endpoints, which is emptied once the server is created",
        )?
        .param(
            "tls_config",
            tls_server_config.declaration(),
            "TLS server configuration, which is copied",
        )?
        .param(
            "authorization_handler",
        authorization_handler,
            "Authorization handler"
        )?
        .param("decode_level", common.decode_level.clone(), "Decode levels for this server")?
        .returns(server.clone(), "Modbus Security (TLS) server instance")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a Modbus Security (TLS) server.")
            .details("This server requires that the client certificate contains the role extension and authorizes each request against the supplied handler.")
            .details("Recommended port for Modbus Security is 802.")
            .details("When the maximum number of concurrent sessions is reached, the oldest session is closed."))?
        .build_static("create_tls_with_authz")?;

    let tls_constructor_raw = lib
        .define_function("server_create_tls")?
        .param(
            "runtime",
            common.runtime_handle.clone(),
            "runtime on which to spawn the server",
        )?
        .param("address", StringType, address_doc)?
        .param("port", Primitive::U16, port_doc)?
        .param("filter", address_filter.declaration(), "Filter used to limit which IP address(es) can connect")?
        .param("max_sessions", Primitive::U16, "Maximum number of concurrent sessions. A connection becomes a session once its TLS handshake completes; if that exceeds the maximum, the oldest session is closed. The server runs up to 16 TLS handshakes at once, each limited to 5 seconds, and closes a new connection while 16 are running. Zero is treated as one.")?
        .param(
            "endpoints",
            handler_map.declaration(),
            "map of endpoints, which is emptied once the server is created",
        )?
        .param(
            "tls_config",
            tls_server_config.declaration(),
            "TLS server configuration, which is copied",
        )?
        .param("decode_level", common.decode_level.clone(), "Decode levels for this server")?
        .returns(server.clone(), "Modbus Security (TLS) server instance")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a TLS server that does NOT require the client role extension")
            .details("This functionality is not standardized by Modbus.org, but nevertheless is commonly implemented")
            .details("When the maximum number of concurrent sessions is reached, the oldest session is closed."))?
        .build_static("create_tls")?;

    let destructor = lib.define_destructor(
        server.clone(),
        "Shut down the server, as {class:server.shutdown()} does, and free it",
    )?;

    let update_fn = lib
        .define_method("update_database", server.clone())?
        .param("unit_id", Primitive::U8, "Unit id of the database to update")?
        .param("transaction", db_update_callback, "Callback invoked when a lock has been acquired")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Update the database associated with a particular unit id. If the unit id exists, lock the database and call user code to perform the transaction").details("If the callback throws an exception, the binding prints it, the changes made before it stay, and this call still succeeds.").details("Don't shut down the runtime from the callback: that can wait forever for a task that waits for the database."))?
        .build()?;

    let set_decode_level_fn = lib
        .define_method("set_decode_level", server.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .fails_with(common.error_type.clone())?
        .doc("Set the decoding level for the server")?
        .build()?;

    let shutdown_fn = lib
        .define_method("shutdown", server.clone())?
        .doc(doc("Shut down the server")
            .details("The server stops accepting connections and closes the ones it has. The call doesn't wait for that: just after it returns, a callback may still run, and the port may still be in use. Calling it again does nothing.")
            .details("The server lets go of its write handlers and databases, so {class:server.update_database()} fails with {enum:param_error.shutdown}. {class:server.set_decode_level()} has no effect. Shutting down doesn't free the object."))?
        .build()?;

    let server = lib.define_class(&server)?
        .static_method(tcp_constructor)?
        .static_method(rtu_constructor)?
        .static_method(tls_constructor_with_authz)?
        .static_method(tls_constructor_raw)?
        .method(update_fn)?
        .method(set_decode_level_fn)?
        .destructor(destructor)?
        .method(shutdown_fn)?
        .doc(doc("Handle to a running server")
            .details("The server runs on a background task until {class:server.shutdown()} is called or this object is destroyed.")
            .details("Its methods may be called from several threads at once."))?
        .build()?;

    Ok(server)
}

fn build_add_method(
    lib: &mut LibraryBuilder,
    db: &ClassDeclarationHandle,
    snake_name: &str,
    value_type: Primitive,
) -> BackTraced<MethodHandle> {
    let spaced_name = snake_name.replace('_', " ");

    let method = lib
        .define_method(format!("add_{snake_name}"), db.clone())?
        .param(
            "index",
            Primitive::U16,
            format!("Address of the {spaced_name}"),
        )?
        .param(
            "value",
            value_type,
            format!("Initial value of the {spaced_name}"),
        )?
        .returns(Primitive::Bool, "true if the value is new, false otherwise")?
        .doc(format!("Add a new {spaced_name} to the database"))?
        .build()?;

    Ok(method)
}

fn build_get_method(
    lib: &mut LibraryBuilder,
    db: &ClassDeclarationHandle,
    snake_name: &str,
    value_type: Primitive,
    error_type: &ErrorTypeHandle,
) -> BackTraced<MethodHandle> {
    let spaced_name = snake_name.replace('_', " ");

    let method = lib
        .define_method(format!("get_{snake_name}"), db.clone())?
        .param(
            "index",
            Primitive::U16,
            format!("Address of the {spaced_name}"),
        )?
        .returns(value_type, "Current value of the point")?
        .fails_with(error_type.clone())?
        .doc(format!(
            "Get the current {spaced_name} value of the database"
        ))?
        .build()?;

    Ok(method)
}

fn build_delete_method(
    lib: &mut LibraryBuilder,
    db: &ClassDeclarationHandle,
    snake_name: &str,
) -> BackTraced<MethodHandle> {
    let spaced_name = snake_name.replace('_', " ");

    let method = lib
        .define_method(format!("delete_{snake_name}"), db.clone())?
        .param(
            "index",
            Primitive::U16,
            format!("Address of the {spaced_name}"),
        )?
        .returns(
            Primitive::Bool,
            "true if the point was defined, false otherwise",
        )?
        .doc(format!("Remove a {spaced_name} address from the database"))?
        .build()?;

    Ok(method)
}

fn build_update_method(
    lib: &mut LibraryBuilder,
    db: &ClassDeclarationHandle,
    snake_name: &str,
    value_type: Primitive,
) -> BackTraced<MethodHandle> {
    let spaced_name = snake_name.replace('_', " ");

    let method = lib
        .define_method(format!("update_{snake_name}"), db.clone())?
        .param(
            "index",
            Primitive::U16,
            format!("Address of the {spaced_name}"),
        )?
        .param(
            "value",
            value_type,
            format!("New value of the {spaced_name}"),
        )?
        .returns(
            Primitive::Bool,
            "true if the address is defined, false otherwise",
        )?
        .doc(format!(
            "Update the current value of a {spaced_name} in the database"
        ))?
        .build()?;

    Ok(method)
}

fn build_database_class(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let database = lib.declare_class("database")?;

    let add_coil_method = build_add_method(lib, &database, "coil", Primitive::Bool)?;
    let add_discrete_input_method =
        build_add_method(lib, &database, "discrete_input", Primitive::Bool)?;
    let add_holding_register_method =
        build_add_method(lib, &database, "holding_register", Primitive::U16)?;
    let add_input_register_method =
        build_add_method(lib, &database, "input_register", Primitive::U16)?;

    let get_coil_method =
        build_get_method(lib, &database, "coil", Primitive::Bool, &common.error_type)?;
    let get_discrete_input_method = build_get_method(
        lib,
        &database,
        "discrete_input",
        Primitive::Bool,
        &common.error_type,
    )?;
    let get_holding_register_method = build_get_method(
        lib,
        &database,
        "holding_register",
        Primitive::U16,
        &common.error_type,
    )?;
    let get_input_register_method = build_get_method(
        lib,
        &database,
        "input_register",
        Primitive::U16,
        &common.error_type,
    )?;

    let update_coil_method = build_update_method(lib, &database, "coil", Primitive::Bool)?;
    let update_discrete_input_method =
        build_update_method(lib, &database, "discrete_input", Primitive::Bool)?;
    let update_holding_register_method =
        build_update_method(lib, &database, "holding_register", Primitive::U16)?;
    let update_input_register_method =
        build_update_method(lib, &database, "input_register", Primitive::U16)?;

    let delete_coil_method = build_delete_method(lib, &database, "coil")?;
    let delete_discrete_input_method = build_delete_method(lib, &database, "discrete_input")?;
    let delete_holding_register_method = build_delete_method(lib, &database, "holding_register")?;
    let delete_input_register_method = build_delete_method(lib, &database, "input_register")?;

    let class = lib
        .define_class(&database)?
        // add methods
        .method(add_coil_method)?
        .method(add_discrete_input_method)?
        .method(add_holding_register_method)?
        .method(add_input_register_method)?
        // get methods
        .method(get_coil_method)?
        .method(get_discrete_input_method)?
        .method(get_holding_register_method)?
        .method(get_input_register_method)?
        // update methods
        .method(update_coil_method)?
        .method(update_discrete_input_method)?
        .method(update_holding_register_method)?
        .method(update_input_register_method)?
        // delete methods
        .method(delete_coil_method)?
        .method(delete_discrete_input_method)?
        .method(delete_holding_register_method)?
        .method(delete_input_register_method)?
        // docs
        .doc("Class used to add, remove, update, and retrieve values")?
        .build()?;

    Ok(class)
}

fn build_handler_map(
    lib: &mut LibraryBuilder,
    database: &ClassDeclarationHandle,
    db_update_callback: SynchronousInterface,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let write_handler = build_write_handler_interface(lib, database, common)?;

    let device_map = lib.declare_class("device_map")?;

    let constructor = lib
        .define_constructor(device_map.clone())?
        .doc("Create a device map that will be used to bind devices to a server endpoint")?
        .build()?;

    let destructor = lib.define_destructor(
        device_map.clone(),
        "Destroy a previously created device map",
    )?;

    let map_add_endpoint = lib
        .define_method("add_endpoint", device_map.clone())?
        .param("unit_id", Primitive::U8, "Unit id of the endpoint")?
        .param(
            "handler",
            write_handler,
            "Callback interface for handling write operations for this device",
        )?
        .param(
            "configure",
            db_update_callback,
            "One-time callback interface configuring the initial state of the database",
        )?
        .returns(
            Primitive::Bool,
            "True if the unit id doesn't already exist, false otherwise",
        )?
        .doc(doc("Add an endpoint to the map").details("If the configuration callback throws an exception, the binding prints it, and the endpoint is added with what the callback configured before it."))?
        .build()?;

    let class = lib
        .define_class(&device_map)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(map_add_endpoint)?
        .doc("Maps endpoint handlers to Modbus address")?
        .build()?;

    Ok(class)
}

fn build_authorization_handler(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<AsynchronousInterface> {
    let auth_result = lib
        .define_enum("authorization")?
        .push("allow", "Client is authorized to perform the operation")?
        .push("deny", "Client is NOT authorized to perform the operation")?
        .doc("Authorization result used by {interface:authorization_handler}")?
        .build()?;

    // a handler that fails grants nothing
    let deny = auth_result.value("deny")?;

    let definition = lib
        .define_interface(
            "authorization_handler",
            doc("User implemented interface defines which request and roles are allowed for different functions when implementing Modbus security.").details("If a callback throws an exception, the request is denied."),
        )?
        .begin_callback("read_coils", "Authorize a Read Coils request")?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "read_discrete_inputs",
            "Authorize a Read Discrete Inputs request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "read_holding_registers",
            "Authorize a Read Holding Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "read_input_registers",
            "Authorize a Read Input Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback("write_single_coil", "Authorize a Write Single Coil request")?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("index", Primitive::U16, "Target index")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "write_single_register",
            "Authorize a Write Single Register request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("index", Primitive::U16, "Target index")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "write_multiple_coils",
            "Authorize a Write Multiple Coils request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to write")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result.clone(), "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .begin_callback(
            "write_multiple_registers",
            "Authorize a Write Multiple Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to write")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns(auth_result, "Authorization result")?
        .fallback_on_failure(deny.clone())?
        .end_callback()?
        .build_async()?;

    Ok(definition)
}

fn build_tls_server_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let config = lib.declare_class("tls_server_config")?;

    let trust_ca = lib
        .define_function("tls_server_config_trust_ca")?
        .param("ca_cert_path", StringType, CA_CERT_PATH)?
        .param(
            "identity",
            common.tls_identity_files.clone(),
            "The server's certificate and private key",
        )?
        .param(
            "min_version",
            common.min_tls_version.clone(),
            "Minimum TLS version the server accepts",
        )?
        .returns(config.clone(), "The configuration")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Trust clients whose certificate a certificate authority (CA) issued")
            .details("Every client must present a certificate that chains to one of the trusted certificates, directly or through intermediate certificates that the client presents. The server doesn't check the client's name.")
            .details(TLS_FACTORY_ERRORS))?
        .build_static("trust_ca")?;

    let pin_certificate = lib
        .define_function("tls_server_config_pin_certificate")?
        .param(
            "client_cert_path",
            StringType,
            "Path to the clients' PEM-encoded certificate, the only one in the file",
        )?
        .param(
            "identity",
            common.tls_identity_files.clone(),
            "The server's certificate and private key",
        )?
        .param(
            "min_version",
            common.min_tls_version.clone(),
            "Minimum TLS version the server accepts",
        )?
        .returns(config.clone(), "The configuration")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Accept only one exact client certificate, commonly used with self-signed certificates")
            .details("Every client must present this same certificate, and only that one. It must be a byte-for-byte match with the one in the file and currently valid.")
            .details(TLS_FACTORY_ERRORS))?
        .build_static("pin_certificate")?;

    let destructor = lib.define_destructor(
        config.clone(),
        doc("Destroy the configuration").details("This must be the last call on the object."),
    )?;

    let config = lib
        .define_class(&config)?
        .static_method(trust_ca)?
        .static_method(pin_certificate)?
        .destructor(destructor)?
        .doc(
            doc("TLS configuration of a server, which says which clients it trusts")
                .details("It never changes. It can be used for any number of servers, and from several threads at once."),
        )?
        .build()?;

    Ok(config)
}

fn build_write_handler_interface(
    lib: &mut LibraryBuilder,
    database: &ClassDeclarationHandle,
    common: &CommonDefinitions,
) -> BackTraced<AsynchronousInterface> {
    let write_result = build_write_result_struct(lib, common)?;

    let failure = write_result.zero_parameter_initializer("failure_init")?;

    let interface = lib
        .define_interface(
            "write_handler",
            doc("Interface used to handle write requests received from the client").details("If a callback throws an exception, the client receives {enum:modbus_exception.server_device_failure}."),
        )?
        // --- write single coil ---
        .begin_callback(
            "write_single_coil",
            "Write a single coil received from the client",
        )?
        .param("index", Primitive::U16, "Index of the coil")?
        .param("value", Primitive::Bool, "Value of the coil to write")?
        .param(
            "database",
            database.clone(),
            "Database interface for updates",
        )?
        .returns(
            write_result.clone(),
            "Struct describing the result of the operation",
        )?
        .fallback_on_failure(failure.clone())?
        .end_callback()?
        // --- write single register ---
        .begin_callback(
            "write_single_register",
            "write a single register received from the client",
        )?
        .param("index", Primitive::U16, "Index of the register")?
        .param("value", Primitive::U16, "Value of the register to write")?
        .param(
            "database",
            database.clone(),
            "Database interface for updates",
        )?
        .returns(
            write_result.clone(),
            "Struct describing the result of the operation",
        )?
        .fallback_on_failure(failure.clone())?
        .end_callback()?
        // --- write multiple coils ---
        .begin_callback(
            "write_multiple_coils",
            "Write multiple coils received from the client",
        )?
        .param("start", Primitive::U16, "Starting address")?
        .param(
            "it",
            common.bit_iterator.clone(),
            "Iterator over coil values",
        )?
        .param(
            "database",
            database.clone(),
            "Database interface for updates",
        )?
        .returns(
            write_result.clone(),
            "Struct describing the result of the operation",
        )?
        .fallback_on_failure(failure.clone())?
        .end_callback()?
        // --- write multiple registers ---
        .begin_callback(
            "write_multiple_registers",
            "Write multiple registers received from the client",
        )?
        .param("start", Primitive::U16, "Starting address")?
        .param(
            "it",
            common.register_iterator.clone(),
            "Iterator over register values",
        )?
        .param(
            "database",
            database.clone(),
            "Database interface for updates",
        )?
        .returns(
            write_result,
            "Struct describing the result of the operation",
        )?
        .fallback_on_failure(failure.clone())?
        .end_callback()?
        // -------------------------------
        .build_async()?;

    Ok(interface)
}

fn build_write_result_struct(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<UniversalStructHandle> {
    let success_field = Name::create("success")?;
    let exception_field = Name::create("exception")?;
    let raw_exception_field = Name::create("raw_exception")?;

    let write_result = lib.declare_universal_struct("write_result")?;
    let write_result = lib
        .define_universal_struct(write_result)?
        .add(success_field.clone(), Primitive::Bool, "true if the operation was successful, false otherwise. Error details found in the exception field.")?
        .add(exception_field.clone(), common.exception.clone(), "Exception enumeration. If {enum:modbus_exception.unknown}, look at the raw value")?
        .add(raw_exception_field.clone(), Primitive::U8, "Raw exception value when {struct:write_result.exception} field is {enum:modbus_exception.unknown}")?
        .doc(
            doc("Describes to the server if a write operation was successful or not.")
                .details("May either be 'success' or an exception code returned to the client.")
                .details("Used in implementations of the {interface:write_handler}.")
        )?
        .end_fields()?
        // success initializer
        .begin_initializer("success_init", InitializerType::Static, "Initialize a {struct:write_result} to indicate a successful write operation")?
        .default(&success_field, true)?
        .default_variant(&exception_field, "unknown")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        // failure initializer, also what a write handler that fails returns
        .begin_initializer("failure_init", InitializerType::Static, "Initialize a {struct:write_result} to indicate that the write failed, which the client receives as {enum:modbus_exception.server_device_failure}")?
        .default(&success_field, false)?
        .default_variant(&exception_field, "server_device_failure")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        // exception initializer
        .begin_initializer("exception_init", InitializerType::Static, "Initialize a {struct:write_result} to indicate a standard Modbus exception")?
        .default(&success_field, false)?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        // raw exception initializer
        .begin_initializer("raw_exception_init", InitializerType::Static, "Initialize a {struct:write_result} to indicate a non-standard Modbus exception")?
        .default(&success_field, false)?
        .default_variant(&exception_field, "unknown")?
        .end_initializer()?
        .build()?;

    Ok(write_result)
}

fn define_address_filter(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let address_filter = lib.declare_class("address_filter")?;

    let address_filter_any_fn = lib
        .define_function("address_filter_any")?
        .returns(address_filter.clone(), "Address filter")?
        .doc("Create an address filter that accepts any IP address")?
        .build_static("any")?;

    let constructor = lib
        .define_constructor(address_filter.clone())?
        .param("address", StringType, "IP address to accept")?
        .fails_with(common.error_type.clone())?
        .doc(
            doc("Create an address filter that matches one or more IP addresses. Ipv4 or IPv6 addresses are allowed.")
                .details("Examples: 192.168.1.26, 192.168.0.*, *.*.*.*")
                .details("Wildcards are only supported for IPv4 addresses")
                .details("IPv4 addresses also match clients that connect with the IPv4-mapped IPv6 form (::ffff:a.b.c.d), e.g. to a server bound to [::]"),
        )?
        .build()?;

    let add = lib
        .define_method("add", address_filter.clone())?
        .param("address", StringType, "IP address to add")?
        .fails_with(common.error_type.clone())?
        .doc(
            doc("Add an allowed IP address to the filter")
                .details("This function may only be called if the AddressFilter was initially constructed with a single static address")
        )?
        .build()?;

    let destructor = lib.define_destructor(address_filter.clone(), "Destroy an address filter")?;

    let address_filter = lib
        .define_class(&address_filter)?
        .constructor(constructor)?
        .destructor(destructor)?
        .static_method(address_filter_any_fn)?
        .method(add)?
        .doc("Filter used to restrict which IP addresses may communicate with a server")?
        .build()?;

    Ok(address_filter)
}
