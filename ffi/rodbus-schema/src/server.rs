// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use crate::common::{CA_CERT_PATH, CommonDefinitions, TLS_FACTORY_ERRORS};

use oo_bindgen::model::*;

pub(crate) fn build(lib: &mut LibraryBuilder, common: &CommonDefinitions) -> BackTraced<()> {
    let database = build_database_class(lib, common)?;
    let device = build_device(lib, &database.declaration())?;
    let device_map = build_device_map(lib, common, &database.declaration(), &device)?;
    let tcp_config = build_tcp_server_config(lib, common)?;
    let rtu_config = build_rtu_server_config(lib, common)?;
    let tls_config = build_tls_server_config(lib, common)?;
    let authorization_handler = build_authorization_handler(lib, common)?;

    let server = lib.declare_class("server")?;

    let start_tcp = lib
        .define_function("server_start_tcp")?
        .param("runtime", common.runtime_handle.clone(), RUNTIME)?
        .param("config", tcp_config.declaration(), CONFIG)?
        .param("map", device_map.declaration(), MAP)?
        .returns(server.clone(), "The running server")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Start a TCP server").details(START_TCP_ERRORS))?
        .build_static("start_tcp")?;

    let start_tls = lib
        .define_function("server_start_tls")?
        .param("runtime", common.runtime_handle.clone(), RUNTIME)?
        .param("config", tcp_config.declaration(), CONFIG)?
        .param("tls_config", tls_config.declaration(), TLS_CONFIG)?
        .param("map", device_map.declaration(), MAP)?
        .returns(server.clone(), "The running server")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Start a TLS server that lets any authenticated client make any request")
            .details("The client's certificate needs no role. This isn't standardized, but it's commonly implemented.")
            .details(START_TCP_ERRORS))?
        .build_static("start_tls")?;

    let start_tls_with_authorization = lib
        .define_function("server_start_tls_with_authorization")?
        .param("runtime", common.runtime_handle.clone(), RUNTIME)?
        .param("config", tcp_config.declaration(), CONFIG)?
        .param("tls_config", tls_config.declaration(), TLS_CONFIG)?
        .param("map", device_map.declaration(), MAP)?
        .param(
            "handler",
            authorization_handler,
            "Handler that authorizes each request. A call that fails uses it up too.",
        )?
        .returns(server.clone(), "The running server")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Start a Modbus Security (TLS) server, which authorizes each request by the client's role")
            .details("The client's certificate must contain the role extension. The recommended port is 802.")
            .details(START_TCP_ERRORS))?
        .build_static("start_tls_with_authorization")?;

    let start_rtu = lib
        .define_function("server_start_rtu")?
        .param("runtime", common.runtime_handle.clone(), RUNTIME)?
        .param("config", rtu_config.declaration(), CONFIG)?
        .param("map", device_map.declaration(), MAP)?
        .returns(server.clone(), "The running server")?
        .fails_with(common.error_type.clone())?
        .doc(doc("Start an RTU server").details(
            "The server opens the serial port in the background, and reopens it if it fails.",
        ))?
        .build_static("start_rtu")?;

    let destructor = lib.define_destructor(
        server.clone(),
        doc("Shut down the server, as {class:server.shutdown()} does, and free it")
            .details("This must be the last call on the object."),
    )?;

    let get_local_port = lib
        .define_method("get_local_port", server.clone())?
        .returns(
            Primitive::U16,
            "The port, or zero for a server on a serial port",
        )?
        .doc(doc("Get the TCP port that the server is bound to").details("This is how to learn the port that the system chose for a server on port 0. It stays the same after a shutdown."))?
        .build()?;

    let set_decode_level = lib
        .define_method("set_decode_level", server.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .doc(doc("Set the decoding level of the server and its sessions").details("Each session takes it at its next step. The call doesn't wait for that, and has no effect once the server has shut down."))?
        .build()?;

    let shutdown = lib
        .define_method("shutdown", server.clone())?
        .doc(doc("Shut down the server")
            .details("The server stops accepting connections, closes the ones it has, and then lets go of its write handlers. The call doesn't wait for that: just after it returns, a callback may still run, and the port may still be in use. Calling it again does nothing.")
            .details("The databases stay usable through each {class:device}. Shutting down doesn't free the object."))?
        .build()?;

    lib.define_class(&server)?
        .static_method(start_tcp)?
        .static_method(start_tls)?
        .static_method(start_tls_with_authorization)?
        .static_method(start_rtu)?
        .method(get_local_port)?
        .method(set_decode_level)?
        .destructor(destructor)?
        .method(shutdown)?
        .doc(doc("Handle to a running server")
            .details("The server runs on a background task until {class:server.shutdown()} is called or this object is destroyed.")
            .details("In .NET and Java, keep a reference to it for as long as the server should run. The garbage collector stops a server that is only used through its {class:device} objects.")
            .details("Its methods may be called from several threads at once."))?
        .build()?;

    Ok(())
}

const RUNTIME: &str = "Runtime on which to run the server";
const CONFIG: &str = "Configuration of the server, which is copied";
const TLS_CONFIG: &str = "TLS configuration of the server, which is copied";
const MAP: &str = "Devices of the server. The call uses the map up, also when it fails.";

const START_TCP_ERRORS: &str = "The server is listening when this returns. Fails with {enum:param_error.server_bind_error} if the port can't be bound, for example because another program uses it.";

/// What the documentation of a configuration that any number of servers can use ends with
const REUSABLE_CONFIG: &str = "It can be used for any number of servers. Each one copies it, so later changes don't affect that server. Use it from one thread at a time.";

fn build_tcp_server_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let address_filter = define_address_filter(lib, common)?;

    let config = lib.declare_class("tcp_server_config")?;

    let constructor = lib
        .define_constructor(config.clone())?
        .param(
            "address",
            StringType,
            "Local IP address (v4/v6) to listen on: '0.0.0.0' for all adapters, '127.0.0.1' for localhost, or the address of a particular network adapter. A link-local IPv6 address needs the index of its adapter, as in 'fe80::1%3'.",
        )?
        .param(
            "port",
            Primitive::U16,
            "Port to listen on. With zero the system chooses one, which {class:server.get_local_port()} returns.",
        )?
        .fails_with(common.error_type.clone())?
        .doc(doc("Create a configuration with the default of every option").details(
            "Fails with {enum:param_error.invalid_ip_address} if the address isn't an IP address.",
        ))?
        .build()?;

    let destructor = lib.define_destructor(config.clone(), "Destroy the configuration")?;

    let set_filter = lib
        .define_method("set_filter", config.clone())?
        .param(
            "filter",
            address_filter.declaration(),
            "Addresses that may connect, which are copied",
        )?
        .doc(doc("Set which client addresses may connect (default: any address)")
            .details("The server closes a connection from any other address before reading from it.")
            .details("In C, a null filter makes each start fail with {enum:param_error.null_parameter} until another one is set."))?
        .build()?;

    let set_max_sessions = lib
        .define_method("set_max_sessions", config.clone())?
        .param(
            "max",
            Primitive::U16,
            "Number of sessions. Zero is treated as one.",
        )?
        .doc(doc("Set the maximum number of concurrent sessions (default: 16)").details("When a new connection would exceed it, the oldest session is closed. With TLS, a connection becomes a session once its handshake completes."))?
        .build()?;

    let set_no_delay = lib
        .define_method("set_no_delay", config.clone())?
        .param("value", Primitive::Bool, "Whether TCP_NODELAY is set")?
        .doc(doc("Set TCP_NODELAY on each accepted connection (default: true)")
            .details("True disables Nagle's algorithm, so the operating system sends each response as soon as it is written, which suits Modbus. False lets it combine small writes, which can send fewer packets to a client that sends several requests at once, but can delay responses."))?
        .build()?;

    let set_decode_level = define_set_decode_level(lib, common, &config)?;

    let config = lib
        .define_class(&config)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(set_filter)?
        .method(set_max_sessions)?
        .method(set_no_delay)?
        .method(set_decode_level)?
        .doc(doc("Configuration of a TCP or TLS server").details(REUSABLE_CONFIG))?
        .build()?;

    Ok(config)
}

fn build_rtu_server_config(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
) -> BackTraced<ClassHandle> {
    let config = lib.declare_class("rtu_server_config")?;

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

    let set_retry_strategy = lib
        .define_method("set_retry_strategy", config.clone())?
        .param(
            "strategy",
            common.retry_strategy.clone(),
            "Delays between attempts",
        )?
        .doc("Set how long to wait before reopening the serial port after it can't be opened or fails (default: 1 second, doubling up to 10 seconds)")?
        .build()?;

    let set_decode_level = define_set_decode_level(lib, common, &config)?;

    let config = lib
        .define_class(&config)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(set_retry_strategy)?
        .method(set_decode_level)?
        .doc(doc("Configuration of an RTU server").details("Each server copies it, so later changes don't affect that server. Use it from one thread at a time."))?
        .build()?;

    Ok(config)
}

fn define_set_decode_level(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    config: &ClassDeclarationHandle,
) -> BackTraced<Method<Unvalidated>> {
    let method = lib
        .define_method("set_decode_level", config.clone())?
        .param("level", common.decode_level.clone(), "Decoding level")?
        .doc("Set the decoding level that a server starts with, which {class:server.set_decode_level()} changes later (default: nothing)")?
        .build()?;

    Ok(method)
}

/// Where a device's mutex is documented
const DEVICE_MUTEX: &str = "Each device has one mutex. A request holds it while it reads the values or runs the write handler. A transaction holds it while it runs.";

fn build_device(
    lib: &mut LibraryBuilder,
    database: &ClassDeclarationHandle,
) -> BackTraced<ClassHandle> {
    let transaction = lib
        .define_interface(
            "database_transaction",
            doc("Transaction on the database of a device").details("If it throws an exception, the binding prints it, and the changes made before it stay."),
        )?
        .begin_callback(
            "execute",
            "Called once, with the device locked, on the thread that started the transaction",
        )?
        .param(
            "database",
            database.clone(),
            "Database of the device, valid only during the call",
        )?
        .enable_functional_transform()
        .end_callback()?
        .build_sync()?;

    let device = lib.declare_class("device")?;

    let destructor = lib.define_destructor(
        device.clone(),
        doc("Free the object, which doesn't remove the device from its map or server")
            .details("This must be the last call on the object."),
    )?;

    let transaction = lib
        .define_method("transaction", device.clone())?
        .param("transaction", transaction, "Transaction to run")?
        .doc(doc("Lock the device and run a transaction on its database")
            .details("It works before the server starts and after it stops.")
            .details("Don't shut down the runtime from the transaction: that can wait forever for a task that waits for the device."))?
        .build()?;

    let device = lib
        .define_class(&device)?
        .method(transaction)?
        .destructor(destructor)?
        .doc(doc("A device of a server, which gives access to its database")
            .details(DEVICE_MUTEX)
            .details("It doesn't keep its server running: in .NET and Java, keep a reference to the {class:server} too.")
            .details("Its methods may be called from several threads at once."))?
        .build()?;

    Ok(device)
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

fn build_remove_method(
    lib: &mut LibraryBuilder,
    db: &ClassDeclarationHandle,
    snake_name: &str,
) -> BackTraced<MethodHandle> {
    let spaced_name = snake_name.replace('_', " ");

    let method = lib
        .define_method(format!("remove_{snake_name}"), db.clone())?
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

    let remove_coil_method = build_remove_method(lib, &database, "coil")?;
    let remove_discrete_input_method = build_remove_method(lib, &database, "discrete_input")?;
    let remove_holding_register_method = build_remove_method(lib, &database, "holding_register")?;
    let remove_input_register_method = build_remove_method(lib, &database, "input_register")?;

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
        .method(remove_coil_method)?
        .method(remove_discrete_input_method)?
        .method(remove_holding_register_method)?
        .method(remove_input_register_method)?
        // docs
        .doc(doc("Values that a device exposes to clients").details("Use it only inside the transaction or write handler that receives it, on the thread that runs it."))?
        .build()?;

    Ok(class)
}

fn build_device_map(
    lib: &mut LibraryBuilder,
    common: &CommonDefinitions,
    database: &ClassDeclarationHandle,
    device: &ClassHandle,
) -> BackTraced<ClassHandle> {
    let write_handler = build_write_handler_interface(lib, database, common)?;

    let device_map = lib.declare_class("device_map")?;

    let constructor = lib
        .define_constructor(device_map.clone())?
        .doc("Create a map without devices")?
        .build()?;

    let destructor = lib.define_destructor(
        device_map.clone(),
        doc("Destroy the map, which doesn't affect a server that was started with it")
            .details("This must be the last call on the object."),
    )?;

    let add_device = lib
        .define_method("add_device", device_map.clone())?
        .param("unit_id", Primitive::U8, "Unit ID of the device")?
        .param(
            "handler",
            write_handler,
            "Handler of the write requests to this device. A call that fails uses it up too.",
        )?
        .returns(
            device.declaration(),
            "The device, whose database has no points yet",
        )?
        .fails_with(common.error_type.clone())?
        .doc(doc("Add a device to the map")
            .details("Add its points with {class:device.transaction()} before the server starts.")
            .details("Fails with {enum:param_error.duplicate_unit_id} if the map has a device with this unit ID."))?
        .build()?;

    let class = lib
        .define_class(&device_map)?
        .constructor(constructor)?
        .destructor(destructor)?
        .method(add_device)?
        .doc(doc("Devices of a server by their unit IDs")
            .details("A start uses the map up, also when it fails: afterwards its methods, and another start with it, fail with {enum:param_error.consumed}. In C, it must still be destroyed.")
            .details("In .NET and Java, a write handler that refers to its map keeps both from being collected until a start uses the map up.")
            .details("Use it from one thread at a time."))?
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

    // for a callback that isn't written, and one that fails
    let deny = auth_result.value("deny")?;

    let definition = lib
        .define_interface(
            "authorization_handler",
            doc("Decides which requests a role may make on a Modbus Security server")
                .details("A callback that isn't written denies the request, and so does one that throws an exception.")
                .details("It is asked about each request. The requests of one session are made one at a time, but calls from several sessions overlap."),
        )?
        .begin_callback("read_coils", "Authorize a Read Coils request")?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "read_discrete_inputs",
            "Authorize a Read Discrete Inputs request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "read_holding_registers",
            "Authorize a Read Holding Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "read_input_registers",
            "Authorize a Read Input Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to read")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback("write_single_coil", "Authorize a Write Single Coil request")?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("index", Primitive::U16, "Target index")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "write_single_register",
            "Authorize a Write Single Register request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("index", Primitive::U16, "Target index")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "write_multiple_coils",
            "Authorize a Write Multiple Coils request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to write")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
        .end_callback()?
        .begin_callback(
            "write_multiple_registers",
            "Authorize a Write Multiple Registers request",
        )?
        .param("unit_id", Primitive::U8, "Target unit ID")?
        .param("range", common.address_range.clone(), "Range to write")?
        .param("role", StringType, "Authenticated Modbus role")?
        .returns_with_default(deny.clone(), "Authorization result")?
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

    let set_max_handshakes = lib
        .define_method("set_max_handshakes", config.clone())?
        .param(
            "max",
            Primitive::U16,
            "Number of handshakes. Zero is treated as one.",
        )?
        .doc(doc("Set how many handshakes each server runs at once (default: 16)")
            .details("When the limit is reached, the server closes each new connection until a handshake finishes. Each one is limited to 5 seconds. Peers that stall their handshakes can hold every place, so on an untrusted network also set a restrictive filter with {class:tcp_server_config.set_filter()}."))?
        .build()?;

    let destructor = lib.define_destructor(
        config.clone(),
        doc("Destroy the configuration").details("This must be the last call on the object."),
    )?;

    let config = lib
        .define_class(&config)?
        .static_method(trust_ca)?
        .static_method(pin_certificate)?
        .destructor(destructor)?
        .method(set_max_handshakes)?
        .doc(
            doc("TLS configuration of a server, which says which clients it trusts")
                .details(REUSABLE_CONFIG),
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

    let not_written = write_result.zero_parameter_initializer("illegal_function")?;
    let failure = write_result.zero_parameter_initializer("server_device_failure")?;

    let interface = lib
        .define_interface(
            "write_handler",
            doc("Handles the write requests to a device")
                .details("Each callback runs with the device locked, and decides what happens to the request with the {struct:write_result} that it returns. The database still has the old values. If the callback changes it, the changes stay, whatever it returns.")
                .details("A callback that isn't written answers with {enum:modbus_exception.illegal_function}, and one that throws an exception with {enum:modbus_exception.server_device_failure}.")
                .details("Calls for one device don't overlap. They do if one object handles several devices."),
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
            "Database of the device, valid only during the call",
        )?
        .returns_with_default(not_written.clone(), "What happens to the request")?
        .fallback_on_failure(failure.clone())?
        .end_callback()?
        // --- write single register ---
        .begin_callback(
            "write_single_register",
            "Write a single register received from the client",
        )?
        .param("index", Primitive::U16, "Index of the register")?
        .param("value", Primitive::U16, "Value of the register to write")?
        .param(
            "database",
            database.clone(),
            "Database of the device, valid only during the call",
        )?
        .returns_with_default(not_written.clone(), "What happens to the request")?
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
            "Iterator over the values, valid only during the call",
        )?
        .param(
            "database",
            database.clone(),
            "Database of the device, valid only during the call",
        )?
        .returns_with_default(not_written.clone(), "What happens to the request")?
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
            "Iterator over the values, valid only during the call",
        )?
        .param(
            "database",
            database.clone(),
            "Database of the device, valid only during the call",
        )?
        .returns_with_default(not_written.clone(), "What happens to the request")?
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
    // In this order, a C struct that is zeroed never stores a value. One that is initialized by position
    // for 1.x, where the first field was a bool, keeps its meaning: false refuses the write, and true
    // is a success that stores nothing.
    let outcome = lib
        .define_enum("write_outcome")?
        .push("exception", "Store nothing, and answer with an exception")?
        .push("handled", "Store nothing, and report success")?
        .push("store", "Store the request's values in the database")?
        .doc("What happens to a write request")?
        .build()?;

    let outcome_field = Name::create("outcome")?;
    let exception_field = Name::create("exception")?;
    let raw_exception_field = Name::create("raw_exception")?;

    let write_result = lib.declare_universal_struct("write_result")?;
    let write_result = lib
        .define_universal_struct(write_result)?
        .add(outcome_field.clone(), outcome, "What happens to the request")?
        .add(exception_field.clone(), common.exception.clone(), "Exception of an {enum:write_outcome.exception}. If it's {enum:modbus_exception.unknown}, look at the raw value.")?
        .add(raw_exception_field.clone(), Primitive::U8, "Raw exception value when the {struct:write_result.exception} field is {enum:modbus_exception.unknown}")?
        .doc(
            doc("What a {interface:write_handler} decides about a request")
                .details("Create it with one of its functions, rather than from its fields."),
        )?
        .end_fields()?
        .begin_initializer("store", InitializerType::Static, doc("Store the request's values in the database, after the callback returns").details("If one of the points doesn't exist, nothing is stored, and the client receives {enum:modbus_exception.illegal_data_address}."))?
        .default_variant(&outcome_field, "store")?
        .default_variant(&exception_field, "unknown")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        .begin_initializer("handled", InitializerType::Static, "Report success without storing anything, for a callback that did what the request needs")?
        .default_variant(&outcome_field, "handled")?
        .default_variant(&exception_field, "unknown")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        // also what a write handler that fails returns
        .begin_initializer("server_device_failure", InitializerType::Static, "Refuse the request with {enum:modbus_exception.server_device_failure}")?
        .default_variant(&outcome_field, "exception")?
        .default_variant(&exception_field, "server_device_failure")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        // also what a callback that isn't written returns
        .begin_initializer("illegal_function", InitializerType::Static, "Refuse the request with {enum:modbus_exception.illegal_function}, since the device doesn't support it")?
        .default_variant(&outcome_field, "exception")?
        .default_variant(&exception_field, "illegal_function")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        .begin_initializer("reject", InitializerType::Static, "Refuse the request with a standard Modbus exception")?
        .default_variant(&outcome_field, "exception")?
        .default(&raw_exception_field, NumberValue::U8(0))?
        .end_initializer()?
        .begin_initializer("reject_raw", InitializerType::Static, "Refuse the request with an exception code that isn't standard")?
        .default_variant(&outcome_field, "exception")?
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
                .details("Fails with {enum:param_error.address_filter_conflict} if the filter was created with a wildcard, or accepts any address.")
        )?
        .build()?;

    let destructor = lib.define_destructor(address_filter.clone(), "Destroy an address filter")?;

    let address_filter = lib
        .define_class(&address_filter)?
        .constructor(constructor)?
        .destructor(destructor)?
        .static_method(address_filter_any_fn)?
        .method(add)?
        .doc(
            doc("Filter used to restrict which IP addresses may communicate with a server")
                .details(
                    "A {class:tcp_server_config} copies it. Use it from one thread at a time.",
                ),
        )?
        .build()?;

    Ok(address_filter)
}
