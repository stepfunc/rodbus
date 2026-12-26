// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// Server example for Rodbus library
//
// usage: server <tcp|rtu|tls-ca|tls-self-signed> [endpoint|serial-port]
//
// Run it from the repository root so the TLS certificate paths resolve.

#include "rodbus.h"

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define USAGE "usage: server <tcp|rtu|tls-ca|tls-self-signed> [endpoint|serial-port]"
#define UNIT_ID 1
#define TCP_ENDPOINT "127.0.0.1:502"
#define TLS_ENDPOINT "127.0.0.1:802"
#define SERIAL_PORT "/dev/ttySIM1"
#define MAX_SESSIONS 10
#define POINT_COUNT 10

// size of the buffers for a console line and for the host of an endpoint
#define LINE_SIZE 256

int serve(rodbus_runtime_t *runtime, const char *transport, const char *argument);
rodbus_device_t *add_device(rodbus_device_map_t *map);
rodbus_server_t *start_server(rodbus_runtime_t *runtime, const char *transport, const char *argument, rodbus_device_map_t *map);
rodbus_server_t *start_tcp_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map);
rodbus_server_t *start_rtu_server(rodbus_runtime_t *runtime, const char *path, rodbus_device_map_t *map);
rodbus_server_t *start_tls_ca_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map);
rodbus_server_t *start_tls_self_signed_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map);
rodbus_server_t *start_tls_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_tls_server_config_t *tls_config, rodbus_device_map_t *map);
void run_server(rodbus_server_t *server, rodbus_device_t *device);
void print_help(void);
void run_command(rodbus_server_t *server, rodbus_device_t *device, const char *cmd);
rodbus_logger_t get_logger(void);
void configure_db(rodbus_database_t *db, void *ctx);
rodbus_write_handler_t get_write_handler(void);
rodbus_authorization_handler_t get_auth_handler(void);
void toggle_coils(rodbus_database_t *db, void *ctx);
void toggle_discrete_inputs(rodbus_database_t *db, void *ctx);
void increment_holding_registers(rodbus_database_t *db, void *ctx);
void increment_input_registers(rodbus_database_t *db, void *ctx);
void print_requested(const char *cmd);
void print_result(const char *cmd, rodbus_param_error_t err);
bool read_line(char *line, size_t size);
bool split_endpoint(const char *endpoint, char *host, size_t host_size, uint16_t *port);
const char *default_argument(const char *transport);
void print_usage(void);

int main(int argc, char *argv[])
{
    // the transport, then optionally the endpoint or serial port
    const char *argument = (argc == 2 || argc == 3) ? default_argument(argv[1]) : NULL;
    if (!argument) {
        print_usage();
        return EXIT_FAILURE;
    }
    const char *transport = argv[1];
    if (argc == 3) {
        argument = argv[2];
    }

    // initialize logging with the default configuration
    rodbus_param_error_t logging_err = rodbus_configure_logging(rodbus_logging_config_init(), get_logger());
    if (logging_err) {
        printf("unable to configure logging: %s\n", rodbus_param_error_to_string(logging_err));
        return EXIT_FAILURE;
    }

    rodbus_runtime_t *runtime = NULL;
    rodbus_runtime_config_t runtime_config = rodbus_runtime_config_init();
    runtime_config.num_core_threads = 4;
    rodbus_param_error_t err = rodbus_runtime_create(runtime_config, &runtime);
    if (err) {
        printf("unable to create runtime: %s\n", rodbus_param_error_to_string(err));
        return EXIT_FAILURE;
    }

    const int result = serve(runtime, transport, argument);

    rodbus_runtime_destroy(runtime);

    return result;
}

// ANCHOR: serve
// start a server with one device, and run the console
int serve(rodbus_runtime_t *runtime, const char *transport, const char *argument)
{
    rodbus_device_map_t *map = rodbus_device_map_create();
    rodbus_device_t *device = add_device(map);
    rodbus_server_t *server = device ? start_server(runtime, transport, argument, map) : NULL;
    rodbus_device_map_destroy(map); // a server that started has taken its devices
    if (!server) {
        rodbus_device_destroy(device);
        return EXIT_FAILURE;
    }

    run_server(server, device);

    rodbus_server_shutdown(server);
    rodbus_server_destroy(server);
    rodbus_device_destroy(device);
    return EXIT_SUCCESS;
}
// ANCHOR_END: serve

// ANCHOR: add_device
// add a device with its points to the map, or print the error and return NULL
rodbus_device_t *add_device(rodbus_device_map_t *map)
{
    rodbus_device_t *device = NULL;
    rodbus_param_error_t err = rodbus_device_map_add_device(map, UNIT_ID, get_write_handler(), &device);
    if (err) {
        printf("unable to add device: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    rodbus_database_transaction_t transaction = {.execute = &configure_db};
    err = rodbus_device_transaction(device, transaction);
    if (err) {
        printf("unable to add points: %s\n", rodbus_param_error_to_string(err));
        rodbus_device_destroy(device);
        return NULL;
    }

    return device;
}
// ANCHOR_END: add_device

// start the server for the transport with the devices of the map, or print the error and return NULL
rodbus_server_t *start_server(rodbus_runtime_t *runtime, const char *transport, const char *argument, rodbus_device_map_t *map)
{
    if (strcmp(transport, "rtu") == 0) {
        return start_rtu_server(runtime, argument, map);
    }

    // the other transports listen on an endpoint
    char host[LINE_SIZE];
    uint16_t port = 0;
    if (!split_endpoint(argument, host, sizeof(host), &port)) {
        printf("invalid endpoint: %s\n", argument);
        return NULL;
    }

    if (strcmp(transport, "tcp") == 0) {
        return start_tcp_server(runtime, host, port, map);
    }
    else if (strcmp(transport, "tls-ca") == 0) {
        return start_tls_ca_server(runtime, host, port, map);
    }
    else {
        // main only accepts known transports, so this is tls-self-signed
        return start_tls_self_signed_server(runtime, host, port, map);
    }
}

// ANCHOR: start_tcp_server
rodbus_server_t *start_tcp_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map)
{
    rodbus_tcp_server_config_t *config = NULL;
    rodbus_param_error_t err = rodbus_tcp_server_config_create(host, port, &config);
    if (err) {
        printf("unable to create configuration: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }
    rodbus_tcp_server_config_set_max_sessions(config, MAX_SESSIONS);
    rodbus_tcp_server_config_set_decode_level(config, rodbus_decode_level_build(RODBUS_APP_DECODE_LEVEL_HEADER, RODBUS_FRAME_DECODE_LEVEL_NOTHING, RODBUS_PHYS_DECODE_LEVEL_NOTHING));

    rodbus_server_t *server = NULL;
    err = rodbus_server_start_tcp(runtime, config, map, &server);
    rodbus_tcp_server_config_destroy(config); // the server has its own copy
    if (err) {
        printf("unable to start server: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    return server;
}
// ANCHOR_END: start_tcp_server

// ANCHOR: start_rtu_server
rodbus_server_t *start_rtu_server(rodbus_runtime_t *runtime, const char *path, rodbus_device_map_t *map)
{
    rodbus_rtu_server_config_t *config = NULL;
    rodbus_param_error_t err = rodbus_rtu_server_config_create(path, rodbus_serial_port_settings_init(), &config);
    if (err) {
        printf("unable to create configuration: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }
    rodbus_rtu_server_config_set_decode_level(config, rodbus_decode_level_build(RODBUS_APP_DECODE_LEVEL_HEADER, RODBUS_FRAME_DECODE_LEVEL_NOTHING, RODBUS_PHYS_DECODE_LEVEL_NOTHING));

    rodbus_server_t *server = NULL;
    err = rodbus_server_start_rtu(runtime, config, map, &server);
    rodbus_rtu_server_config_destroy(config); // the server has its own copy
    if (err) {
        printf("unable to start server: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    return server;
}
// ANCHOR_END: start_rtu_server

// ANCHOR: start_tls_ca_server
rodbus_server_t *start_tls_ca_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map)
{
    rodbus_tls_identity_files_t identity = rodbus_tls_identity_files_init(
        "./certs/ca_chain/server_cert.pem", // server certificate
        "./certs/ca_chain/server_key.pem"   // server private key
    );
    rodbus_tls_server_config_t *tls_config = NULL;
    rodbus_param_error_t err = rodbus_tls_server_config_trust_ca(
        "./certs/ca_chain/ca_cert.pem", // CA certificate
        identity,
        RODBUS_MIN_TLS_VERSION_V12,
        &tls_config
    );
    if (err) {
        printf("unable to create TLS configuration: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    rodbus_server_t *server = start_tls_server(runtime, host, port, tls_config, map);
    rodbus_tls_server_config_destroy(tls_config); // the server has its own copy
    return server;
}
// ANCHOR_END: start_tls_ca_server

// ANCHOR: start_tls_self_signed_server
rodbus_server_t *start_tls_self_signed_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_device_map_t *map)
{
    rodbus_tls_identity_files_t identity = rodbus_tls_identity_files_init(
        "./certs/self_signed/entity2_cert.pem", // server certificate
        "./certs/self_signed/entity2_key.pem"   // server private key
    );
    rodbus_tls_server_config_t *tls_config = NULL;
    rodbus_param_error_t err = rodbus_tls_server_config_pin_certificate(
        "./certs/self_signed/entity1_cert.pem", // client certificate
        identity,
        RODBUS_MIN_TLS_VERSION_V12,
        &tls_config
    );
    if (err) {
        printf("unable to create TLS configuration: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    rodbus_server_t *server = start_tls_server(runtime, host, port, tls_config, map);
    rodbus_tls_server_config_destroy(tls_config); // the server has its own copy
    return server;
}
// ANCHOR_END: start_tls_self_signed_server

// ANCHOR: start_tls_server
rodbus_server_t *start_tls_server(rodbus_runtime_t *runtime, const char *host, uint16_t port, rodbus_tls_server_config_t *tls_config, rodbus_device_map_t *map)
{
    rodbus_tcp_server_config_t *config = NULL;
    rodbus_param_error_t err = rodbus_tcp_server_config_create(host, port, &config);
    if (err) {
        printf("unable to create configuration: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }
    rodbus_tcp_server_config_set_max_sessions(config, MAX_SESSIONS);
    rodbus_tcp_server_config_set_decode_level(config, rodbus_decode_level_build(RODBUS_APP_DECODE_LEVEL_HEADER, RODBUS_FRAME_DECODE_LEVEL_NOTHING, RODBUS_PHYS_DECODE_LEVEL_NOTHING));

    rodbus_server_t *server = NULL;
    err = rodbus_server_start_tls_with_authorization(runtime, config, tls_config, map, get_auth_handler(), &server);
    rodbus_tcp_server_config_destroy(config); // the server has its own copy
    if (err) {
        printf("unable to start server: %s\n", rodbus_param_error_to_string(err));
        return NULL;
    }

    return server;
}
// ANCHOR_END: start_tls_server

// run the console until "x" or the end of input
void run_server(rodbus_server_t *server, rodbus_device_t *device)
{
    print_help();

    char line[LINE_SIZE];
    while (read_line(line, sizeof(line))) {
        if (strcmp(line, "x") == 0) {
            return;
        }
        else if (strcmp(line, "help") == 0) {
            print_help();
        }
        else {
            run_command(server, device, line);
        }
    }
}

void print_help(void)
{
    printf("Commands:\n");
    printf("  help - print this list\n");
    printf("  x - exit\n");
    printf("  ed - enable protocol decoding\n");
    printf("  dd - disable protocol decoding\n");
    printf("  uc - toggle every coil\n");
    printf("  udi - toggle every discrete input\n");
    printf("  uhr - increment every holding register\n");
    printf("  uir - increment every input register\n");
}

void run_command(rodbus_server_t *server, rodbus_device_t *device, const char *cmd)
{
    // the decode level commands only queue the change
    if (strcmp(cmd, "ed") == 0) {
        rodbus_decode_level_t level = rodbus_decode_level_build(RODBUS_APP_DECODE_LEVEL_VALUES, RODBUS_FRAME_DECODE_LEVEL_HEADER, RODBUS_PHYS_DECODE_LEVEL_LENGTH);
        rodbus_server_set_decode_level(server, level);
        print_requested(cmd);
    }
    else if (strcmp(cmd, "dd") == 0) {
        rodbus_server_set_decode_level(server, rodbus_decode_level_nothing());
        print_requested(cmd);
    }
    else if (strcmp(cmd, "uc") == 0) {
        // ANCHOR: update_coil
        rodbus_database_transaction_t transaction = {.execute = &toggle_coils};
        rodbus_param_error_t err = rodbus_device_transaction(device, transaction);
        // ANCHOR_END: update_coil
        print_result(cmd, err);
    }
    else if (strcmp(cmd, "udi") == 0) {
        rodbus_database_transaction_t transaction = {.execute = &toggle_discrete_inputs};
        print_result(cmd, rodbus_device_transaction(device, transaction));
    }
    else if (strcmp(cmd, "uhr") == 0) {
        rodbus_database_transaction_t transaction = {.execute = &increment_holding_registers};
        print_result(cmd, rodbus_device_transaction(device, transaction));
    }
    else if (strcmp(cmd, "uir") == 0) {
        rodbus_database_transaction_t transaction = {.execute = &increment_input_registers};
        print_result(cmd, rodbus_device_transaction(device, transaction));
    }
    else {
        printf("%s: unknown command, type help for a list\n", cmd);
    }
}

// callback which will receive log messages: each one already ends in a newline
void on_log_message(rodbus_log_level_t level, const char *message, void *ctx)
{
    printf("%s", message);
}

rodbus_logger_t get_logger(void)
{
    return (rodbus_logger_t){
        .on_message = &on_log_message,
        .on_destroy = NULL,
        .ctx = NULL,
    };
}

// ANCHOR: configure_db
// POINT_COUNT points of each type, starting at index 0
void configure_db(rodbus_database_t *db, void *ctx)
{
    for (uint16_t i = 0; i < POINT_COUNT; ++i) {
        rodbus_database_add_coil(db, i, false);
        rodbus_database_add_discrete_input(db, i, false);
        rodbus_database_add_holding_register(db, i, 0);
        rodbus_database_add_input_register(db, i, 0);
    }
}
// ANCHOR_END: configure_db

// ANCHOR: write_handler
// each callback prints the values, which the server then stores if all the points exist
rodbus_write_result_t on_write_single_coil(uint16_t index, bool value, rodbus_database_t *db, void *ctx)
{
    printf("write coil %u: %s\n", index, value ? "true" : "false");
    return rodbus_write_result_store();
}

rodbus_write_result_t on_write_single_register(uint16_t index, uint16_t value, rodbus_database_t *db, void *ctx)
{
    printf("write holding register %u: %u\n", index, value);
    return rodbus_write_result_store();
}

rodbus_write_result_t on_write_multiple_coils(uint16_t start, rodbus_bit_value_iterator_t *it, rodbus_database_t *db, void *ctx)
{
    rodbus_bit_value_t *bit = NULL;
    while ((bit = rodbus_bit_value_iterator_next(it))) {
        printf("write coil %u: %s\n", bit->index, bit->value ? "true" : "false");
    }
    return rodbus_write_result_store();
}

rodbus_write_result_t on_write_multiple_registers(uint16_t start, rodbus_register_value_iterator_t *it, rodbus_database_t *db, void *ctx)
{
    rodbus_register_value_t *reg = NULL;
    while ((reg = rodbus_register_value_iterator_next(it))) {
        printf("write holding register %u: %u\n", reg->index, reg->value);
    }
    return rodbus_write_result_store();
}

rodbus_write_handler_t get_write_handler(void)
{
    return (rodbus_write_handler_t){
        .write_single_coil = &on_write_single_coil,
        .write_single_register = &on_write_single_register,
        .write_multiple_coils = &on_write_multiple_coils,
        .write_multiple_registers = &on_write_multiple_registers,
        .on_destroy = NULL,
        .ctx = NULL,
    };
}
// ANCHOR_END: write_handler

// ANCHOR: auth_handler
// allows any role to read, and only the "operator" role to write
rodbus_authorization_t authorize_read(uint8_t unit_id, rodbus_address_range_t range, const char *role, void *ctx)
{
    return RODBUS_AUTHORIZATION_ALLOW;
}

rodbus_authorization_t authorize_write(uint8_t unit_id, const char *role)
{
    if (strcmp(role, "operator") == 0) {
        return RODBUS_AUTHORIZATION_ALLOW;
    }
    printf("denied write to unit %u for role '%s'\n", unit_id, role);
    return RODBUS_AUTHORIZATION_DENY;
}

rodbus_authorization_t authorize_single_write(uint8_t unit_id, uint16_t index, const char *role, void *ctx)
{
    return authorize_write(unit_id, role);
}

rodbus_authorization_t authorize_multiple_write(uint8_t unit_id, rodbus_address_range_t range, const char *role, void *ctx)
{
    return authorize_write(unit_id, role);
}
// ANCHOR_END: auth_handler

// ANCHOR: auth_handler_init
rodbus_authorization_handler_t get_auth_handler(void)
{
    return (rodbus_authorization_handler_t){
        .read_coils = &authorize_read,
        .read_discrete_inputs = &authorize_read,
        .read_holding_registers = &authorize_read,
        .read_input_registers = &authorize_read,
        .write_single_coil = &authorize_single_write,
        .write_single_register = &authorize_single_write,
        .write_multiple_coils = &authorize_multiple_write,
        .write_multiple_registers = &authorize_multiple_write,
        .on_destroy = NULL,
        .ctx = NULL,
    };
}
// ANCHOR_END: auth_handler_init

// ANCHOR: update_coil_callback
// runs with the device locked, so client writes in between aren't lost
void toggle_coils(rodbus_database_t *db, void *ctx)
{
    for (uint16_t i = 0; i < POINT_COUNT; ++i) {
        bool value = false;
        if (rodbus_database_get_coil(db, i, &value) == RODBUS_PARAM_ERROR_OK) {
            rodbus_database_update_coil(db, i, !value);
        }
    }
}
// ANCHOR_END: update_coil_callback

void toggle_discrete_inputs(rodbus_database_t *db, void *ctx)
{
    for (uint16_t i = 0; i < POINT_COUNT; ++i) {
        bool value = false;
        if (rodbus_database_get_discrete_input(db, i, &value) == RODBUS_PARAM_ERROR_OK) {
            rodbus_database_update_discrete_input(db, i, !value);
        }
    }
}

void increment_holding_registers(rodbus_database_t *db, void *ctx)
{
    for (uint16_t i = 0; i < POINT_COUNT; ++i) {
        uint16_t value = 0;
        if (rodbus_database_get_holding_register(db, i, &value) == RODBUS_PARAM_ERROR_OK) {
            rodbus_database_update_holding_register(db, i, (uint16_t)(value + 1)); // 65535 wraps to 0
        }
    }
}

void increment_input_registers(rodbus_database_t *db, void *ctx)
{
    for (uint16_t i = 0; i < POINT_COUNT; ++i) {
        uint16_t value = 0;
        if (rodbus_database_get_input_register(db, i, &value) == RODBUS_PARAM_ERROR_OK) {
            rodbus_database_update_input_register(db, i, (uint16_t)(value + 1)); // 65535 wraps to 0
        }
    }
}

void print_requested(const char *cmd)
{
    printf("%s: requested\n", cmd);
}

void print_result(const char *cmd, rodbus_param_error_t err)
{
    if (err) {
        printf("%s: %s\n", cmd, rodbus_param_error_to_string(err));
    }
    else {
        printf("%s: success\n", cmd);
    }
}

// read one line into the buffer without its line ending, or return false at the end of input;
// a line longer than the buffer is truncated and the rest skipped, so it stays one command
bool read_line(char *line, size_t size)
{
    if (!fgets(line, (int)size, stdin)) {
        return false;
    }
    if (!strchr(line, '\n')) {
        int c = 0;
        while ((c = getchar()) != EOF && c != '\n') {
            // skip the rest of the line
        }
    }
    line[strcspn(line, "\r\n")] = '\0';
    return true;
}

// split "host:port" at the last ':', since the bindings take the host and port separately
bool split_endpoint(const char *endpoint, char *host, size_t host_size, uint16_t *port)
{
    const char *colon = strrchr(endpoint, ':');
    if (!colon || (size_t)(colon - endpoint) >= host_size) {
        return false;
    }

    char *end = NULL;
    unsigned long value = strtoul(colon + 1, &end, 10);
    if (end == colon + 1 || *end != '\0' || value > UINT16_MAX) {
        return false;
    }

    memcpy(host, endpoint, (size_t)(colon - endpoint));
    host[colon - endpoint] = '\0';
    *port = (uint16_t)value;
    return true;
}

// the default endpoint or serial port of a transport, or NULL if the transport is unknown
const char *default_argument(const char *transport)
{
    if (strcmp(transport, "tcp") == 0) {
        return TCP_ENDPOINT;
    }
    else if (strcmp(transport, "rtu") == 0) {
        return SERIAL_PORT;
    }
    else if (strcmp(transport, "tls-ca") == 0 || strcmp(transport, "tls-self-signed") == 0) {
        return TLS_ENDPOINT;
    }
    else {
        return NULL;
    }
}

void print_usage(void)
{
    fprintf(stderr, "%s\n", USAGE);
}
