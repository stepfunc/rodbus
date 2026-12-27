// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use oo_bindgen::model::*;

/// Documentation of the parameter for the trusted authorities of a TLS configuration
pub(crate) const CA_CERT_PATH: &str =
    "Path to the PEM-encoded certificate(s) of the trusted authorities";

/// The errors that every function creating a TLS configuration documents
pub(crate) const TLS_FACTORY_ERRORS: &str = "This reads the files, and fails with {enum:param_error.bad_tls_config} if there is a problem with them, which is logged. Fails with {enum:param_error.no_support} if the library was built without TLS.";

pub(crate) struct CommonDefinitions {
    pub(crate) error_type: ErrorTypeHandle,
    pub(crate) nothing: EnumHandle,
    pub(crate) decode_level: UniversalStructHandle,
    pub(crate) runtime_handle: ClassDeclarationHandle,
    pub(crate) error_info: ErrorTypeHandle,
    pub(crate) address_range: UniversalStructHandle,
    pub(crate) request_param: FunctionArgStructHandle,
    pub(crate) bit_value: UniversalStructHandle,
    pub(crate) register_value: UniversalStructHandle,
    pub(crate) bit_iterator: AbstractIteratorHandle,
    pub(crate) register_iterator: AbstractIteratorHandle,
    pub(crate) exception: EnumHandle,
    pub(crate) serial_settings: FunctionArgStructHandle,
    pub(crate) min_tls_version: EnumHandle,
    pub(crate) tls_identity_files: FunctionArgStructHandle,
    pub(crate) retry_strategy: UniversalStructHandle,
}

impl CommonDefinitions {
    pub(crate) fn build(lib: &mut LibraryBuilder) -> BackTraced<CommonDefinitions> {
        let error_type = build_error_type(lib)?;
        let nothing = build_nothing_type(lib)?;
        let decode_level = crate::decoding::define(lib)?;
        let bit_value = build_bit_value(lib)?;
        let register_value = build_register_value(lib)?;

        Ok(Self {
            error_type: error_type.clone(),
            nothing,
            decode_level,
            runtime_handle: sfio_tokio_ffi::define(lib, error_type)?,
            error_info: build_request_error(lib)?,
            address_range: build_address_range(lib)?,
            request_param: build_request_param(lib)?,
            bit_value: bit_value.clone(),
            register_value: register_value.clone(),
            bit_iterator: build_iterator(lib, &bit_value)?,
            register_iterator: build_iterator(lib, &register_value)?,
            exception: build_exception(lib)?,
            serial_settings: build_serial_params(lib)?,
            min_tls_version: build_min_tls_version(lib)?,
            tls_identity_files: build_tls_identity_files(lib)?,
            retry_strategy: build_retry_strategy(lib)?,
        })
    }
}

fn build_retry_strategy(lib: &mut LibraryBuilder) -> BackTraced<UniversalStructHandle> {
    let min_delay_field = Name::create("min_delay")?;
    let max_delay_field = Name::create("max_delay")?;

    let retry_strategy = lib.declare_universal_struct("retry_strategy")?;
    let retry_strategy = lib
        .define_universal_struct(retry_strategy)?
        .add(
            &min_delay_field,
            DurationType::Milliseconds,
            "Minimum delay between two retries",
        )?
        .add(
            &max_delay_field,
            DurationType::Milliseconds,
            "Maximum delay between two retries",
        )?
        .doc(doc("Retry strategy configuration.").details(
            "The strategy uses an exponential back-off with a minimum and maximum value.",
        ))?
        .end_fields()?
        .begin_initializer(
            "init",
            InitializerType::Normal,
            "Initialize a retry strategy to defaults",
        )?
        .default(&min_delay_field, std::time::Duration::from_secs(1))?
        .default(&max_delay_field, std::time::Duration::from_secs(10))?
        .end_initializer()?
        .build()?;

    Ok(retry_strategy)
}

fn build_error_type(lib: &mut LibraryBuilder) -> BackTraced<ErrorTypeHandle> {
    let definition = lib
        .define_error_type(
            "param_error",
            "param_exception",
            ExceptionType::UncheckedException,
        )?
        .add_error(
            "no_support",
            "The FFI library was compiled without support for this feature",
        )?
        .add_null_error("null_parameter", "Null parameter")?
        .add_error(
            "logging_already_configured",
            "Logging can only be configured once",
        )?
        .add_error("runtime_creation_failure", "Failed to create Tokio runtime")?
        .add_error("runtime_destroyed", "Runtime was already shut down")?
        .add_error(
            "runtime_cannot_block_within_async",
            "Runtime cannot execute blocking call within asynchronous context",
        )?
        .add_error("invalid_ip_address", "Invalid IP address")?
        .add_error(
            "invalid_host",
            "The host is empty, or is neither an IP address nor a host name. The port is a separate argument.",
        )?
        .add_error(
            "address_filter_conflict",
            "The filter was created with a wildcard or accepts any address, so no address can be added",
        )?
        .add_error("invalid_range", "Invalid Modbus address range")?
        .add_error("point_does_not_exist", "The database has no point with this index")?
        .add_error(
            "server_bind_error",
            "Server failed to bind to the specified port",
        )?
        .add_error(
            "invalid_server_name",
            "The server name is neither a DNS name nor an IP address",
        )?
        .add_error("bad_tls_config", "Bad TLS configuration")?
        .add_error("shutdown", "The object was already shut down")?
        .add_error(
            "consumed",
            "A call that was given this object has used it up",
        )?
        .add_error(
            "duplicate_unit_id",
            "The map already has a device with this unit ID",
        )?
        .add_error("invalid_utf8", "String argument was not valid UTF-8")?
        .add_error(
            "too_many_requests",
            "Number of requests exceeds configured limit",
        )?
        .doc("Error type that indicates a bad parameter or bad programmer logic")?
        .build()?;

    Ok(definition)
}

fn build_nothing_type(lib: &mut LibraryBuilder) -> BackTraced<EnumHandle> {
    let definition = lib.define_enum("nothing")?
        .push("nothing", "the only value this enum has")?
        .doc("A single value enum which is used as a placeholder for futures that don't return a value")?
        .build()?;

    Ok(definition)
}

fn build_bit_value(lib: &mut LibraryBuilder) -> BackTraced<UniversalStructHandle> {
    let bit = lib.declare_universal_struct("bit_value")?;
    let bit = lib
        .define_universal_struct(bit)?
        .add("index", Primitive::U16, "Address of the bit")?
        .add("value", Primitive::Bool, "Value of the bit")?
        .doc(doc("Bit value and its address").details("Modbus messages that carry a block of values (read responses and write multiple requests) encode a starting address and the values in address order, but not a per-value address. The library computes the index from the starting address and the value's position as a convenience."))?
        .end_fields()?
        .add_full_initializer("init")?
        .build()?;

    Ok(bit)
}

fn build_register_value(lib: &mut LibraryBuilder) -> BackTraced<UniversalStructHandle> {
    let bit = lib.declare_universal_struct("register_value")?;
    let register = lib
        .define_universal_struct(bit)?
        .add("index", Primitive::U16, "Address of the register")?
        .add("value", Primitive::U16, "Value of the register")?
        .doc(doc("Register value and its address").details("Modbus messages that carry a block of values (read responses and write multiple requests) encode a starting address and the values in address order, but not a per-value address. The library computes the index from the starting address and the value's position as a convenience."))?
        .end_fields()?
        .add_full_initializer("init")?
        .build()?;

    Ok(register)
}

fn build_address_range(lib: &mut LibraryBuilder) -> BackTraced<UniversalStructHandle> {
    let info = lib.declare_universal_struct("address_range")?;
    let info = lib
        .define_universal_struct(info)?
        .add("start", Primitive::U16, "Starting address of the range")?
        .add("count", Primitive::U16, "Number of addresses in the range")?
        .doc("Range of 16-bit addresses sent in a request from the client to the server")?
        .end_fields()?
        .add_full_initializer("init")?
        .build()?;

    Ok(info)
}

fn build_request_param(lib: &mut LibraryBuilder) -> BackTraced<FunctionArgStructHandle> {
    let param = lib.declare_function_argument_struct("request_param")?;
    let param = lib
        .define_function_argument_struct(param)?
        .add("unit_id", Primitive::U8, "Modbus address for the request")?
        .add(
            "timeout",
            DurationType::Milliseconds,
            "Response timeout for the request. It starts once the request was sent, which on a serial port is after the delay between frames and the time the request takes on the line, estimated from the baud rate. A response that doesn't arrive in time is a response timeout. Sending has a limit of its own: a request that can't be written within 30 seconds fails with an I/O error, and the connection (or serial port) is closed and reopened, whatever the client's limit on consecutive response timeouts. A zero timeout is replaced by one millisecond; any other duration is used as given.",
        )?
        .doc("Address and timeout parameters for requests")?
        .end_fields()?
        .add_full_initializer("init")?
        .build()?;

    Ok(param)
}

fn build_iterator(
    lib: &mut LibraryBuilder,
    item_type: &UniversalStructHandle,
) -> BackTraced<AbstractIteratorHandle> {
    let base_name = item_type.name();
    let iter =
        lib.define_iterator_with_lifetime(format!("{base_name}_iterator"), item_type.clone())?;
    Ok(iter)
}

fn build_request_error(lib: &mut LibraryBuilder) -> BackTraced<ErrorTypeHandle> {
    let mut builder = lib
        .define_error_type(
            "request_error",
            "request_exception",
            ExceptionType::CheckedException,
        )?
        .doc(
            doc("Error information returned from asynchronous functions calls.")
                .details("Unlike {enum:param_error}, the values here generally represent spontaneous failures that are outside developer control, e.g. network failures, etc")
        )?
        .add_error(
            "shutdown",
            "The client was shut down before the operation could complete",
        )?
        .add_error("no_connection", "The client had no connection (or open serial port) for the request: it was disabled, connecting, or waiting to retry")?
        .add_error(
            "response_timeout",
            "No valid response was received before the timeout",
        )?
        .add_error("bad_request", "The request was invalid")?
        .add_error(
            "bad_response",
            "The response from the server was received but was improperly formatted",
        )?
        .add_error(
            "io_error",
            "An I/O error occurred on the underlying stream while performing the request",
        )?
        .add_error(
            "bad_framing",
            "A framing error was detected while performing the request",
        )?
        .add_error(
            "internal_error",
            "An unspecified internal error occurred while performing the request",
        )?;

    for (name, _value, desc) in MODBUS_EXCEPTION {
        builder = builder.add_error(format!("modbus_exception_{name}"), desc)?;
    }

    let definition = builder.build()?;

    Ok(definition)
}

fn build_exception(lib: &mut LibraryBuilder) -> BackTraced<EnumHandle> {
    let mut builder = lib
        .define_enum("modbus_exception")?
        .doc("Exception that a server's write handler can return for a request")?;

    for (name, value, desc) in MODBUS_EXCEPTION {
        builder = builder.variant(name, *value as i32, desc)?;
    }

    let definition = builder.build()?;

    Ok(definition)
}

fn build_min_tls_version(lib: &mut LibraryBuilder) -> BackTraced<EnumHandle> {
    let definition = lib
        .define_enum("min_tls_version")?
        .push("v12", "Allow TLS 1.2 and TLS 1.3")?
        .push(
            "v13",
            doc("Allow only TLS 1.3")
                .details("A peer that doesn't support TLS 1.3 fails the handshake."),
        )?
        .doc("Minimum TLS version to allow")?
        .build()?;

    Ok(definition)
}

fn build_tls_identity_files(lib: &mut LibraryBuilder) -> BackTraced<FunctionArgStructHandle> {
    let password_field = Name::create("password")?;

    let files = lib.declare_function_argument_struct("tls_identity_files")?;
    let files = lib
        .define_function_argument_struct(files)?
        .add(
            "certificate_path",
            StringType,
            doc("Path to the PEM-encoded certificate, and any intermediate ones")
                .details("A configuration that pins the peer's certificate needs exactly one certificate in this file too."),
        )?
        .add(
            "private_key_path",
            StringType,
            "Path to the PEM-encoded private key of the certificate",
        )?
        .add(
            &password_field,
            StringType,
            doc("Password of the private key, or an empty string if it isn't encrypted")
                .details("Only PKCS#8 encrypted files are supported."),
        )?
        .doc(
            doc("Files that identify this side of a TLS connection: its certificate and private key")
                .details("The files are read when a {class:tls_client_config} or {class:tls_server_config} is created from it."),
        )?
        .end_fields()?
        .begin_initializer(
            "init",
            InitializerType::Normal,
            "A certificate with a private key that isn't encrypted",
        )?
        .default_string(&password_field, "")?
        .end_initializer()?
        .begin_initializer(
            "init_with_password",
            InitializerType::Normal,
            "A certificate with an encrypted private key and the password that decrypts it",
        )?
        .end_initializer()?
        .build()?;

    Ok(files)
}

fn build_serial_params(lib: &mut LibraryBuilder) -> BackTraced<FunctionArgStructHandle> {
    let data_bits = lib
        .define_enum("data_bits")?
        .push("five", "5 bits per character")?
        .push("six", "6 bits per character")?
        .push("seven", "7 bits per character")?
        .push("eight", "8 bits per character")?
        .doc("Number of bits per character")?
        .build()?;

    let flow_control = lib
        .define_enum("flow_control")?
        .push("none", "No flow control")?
        .push("software", "Flow control using XON/XOFF bytes")?
        .push("hardware", "Flow control using RTS/CTS signals")?
        .doc("Flow control modes")?
        .build()?;

    let parity = lib
        .define_enum("parity")?
        .push("none", "No parity bit")?
        .push("odd", "Parity bit sets odd number of 1 bits")?
        .push("even", "Parity bit sets even number of 1 bits")?
        .doc("Parity checking modes")?
        .build()?;

    let stop_bits = lib
        .define_enum("stop_bits")?
        .push("one", "One stop bit")?
        .push("two", "Two stop bits")?
        .doc("Number of stop bits")?
        .build()?;

    let baud_rate_field = Name::create("baud_rate")?;
    let data_bits_field = Name::create("data_bits")?;
    let flow_control_field = Name::create("flow_control")?;
    let parity_field = Name::create("parity")?;
    let stop_bits_field = Name::create("stop_bits")?;

    let serial_params = lib.declare_function_argument_struct("serial_settings")?;
    let serial_params = lib
        .define_function_argument_struct(serial_params)?
        .add(
            &baud_rate_field,
            Primitive::U32,
            doc("Baud rate (in symbols-per-second)").details("The RTU timing comes from it: frames are sent at least 3.5 character times apart (1.75 ms above 19200 baud), and a partial frame is dropped after the longer of that gap and 50 ms of silence."),
        )?
        .add(
            &data_bits_field,
            data_bits,
            "Number of bits used to represent a character sent on the line",
        )?
        .add(
            &flow_control_field,
            flow_control,
            "Type of signalling to use for controlling data transfer",
        )?
        .add(
            &parity_field,
            parity,
            "Type of parity to use for error checking",
        )?
        .add(
            &stop_bits_field,
            stop_bits,
            "Number of bits to use to signal the end of a character",
        )?
        .doc("Serial port settings")?
        .end_fields()?
        .begin_initializer(
            "init",
            InitializerType::Normal,
            "Initialize a serial port configuration",
        )?
        .default(&baud_rate_field, NumberValue::U32(9600))?
        .default_variant(&data_bits_field, "eight")?
        .default_variant(&flow_control_field, "none")?
        .default_variant(&parity_field, "none")?
        .default_variant(&stop_bits_field, "one")?
        .end_initializer()?
        .build()?;

    Ok(serial_params)
}

const MODBUS_EXCEPTION: &[(&str, u8, &str)] = &[
    (
        "illegal_function",
        0x01,
        "The function code received in the query is not an allowable action for the server",
    ),
    (
        "illegal_data_address",
        0x02,
        "The data address received in the query is not an allowable address for the server",
    ),
    (
        "illegal_data_value",
        0x03,
        "A value contained in the request is not an allowable value for server",
    ),
    (
        "server_device_failure",
        0x04,
        "An unrecoverable error occurred while the server was attempting to perform the requested action",
    ),
    (
        "acknowledge",
        0x05,
        "Specialized use in conjunction with  programming commands. The server has accepted the request and is processing it.",
    ),
    (
        "server_device_busy",
        0x06,
        "Specialized use in conjunction with  programming commands. The server is engaged in processing a long-duration program command, try again later",
    ),
    (
        "memory_parity_error",
        0x08,
        "Specialized use in conjunction with function codes 20 and 21 and reference type 6, to indicate that the extended file area failed to pass a consistency check. The server attempted to read a record file, but detected a parity error in the memory",
    ),
    (
        "gateway_path_unavailable",
        0x0A,
        "Specialized use in conjunction with gateways, indicates that the gateway was unable to allocate an internal communication path from the input port to the output port for processing the request. Usually means that the gateway is mis-configured or overloaded",
    ),
    (
        "gateway_target_device_failed_to_respond",
        0x0B,
        "Specialized use in conjunction with gateways, indicates that no response was obtained from the target device. Usually means that the device is not present on the network",
    ),
    (
        "unknown",
        0xFF,
        "The exception code is not defined in the Modbus specification",
    ),
];
