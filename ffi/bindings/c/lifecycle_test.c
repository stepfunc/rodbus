// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// Shutting an object down doesn't free it, it can be used afterwards, and null arguments and strings that
// aren't UTF-8 are errors.
// Run by ctest.

#include "rodbus.h"

#include <stdio.h>
#include <stdlib.h>

#define PORT 50010

static void check(bool condition, const char *what)
{
    if (!condition) {
        printf("check failed: %s\n", what);
        exit(1);
    }
}

static void check_error(rodbus_param_error_t expected, rodbus_param_error_t actual, const char *what)
{
    if (actual != expected) {
        printf("%s: expected %s, got %s\n", what, rodbus_param_error_to_string(expected), rodbus_param_error_to_string(actual));
        exit(1);
    }
}

static void add_to(void *ctx)
{
    ++*(int *)ctx;
}

// a client's task may release its listener late, so its count outlives every test
static int listeners_released = 0;

static void on_state(rodbus_client_state_t state, void *ctx)
{
    (void)state;
    (void)ctx;
}

// a refused request reports nothing else
static void on_bits(rodbus_bit_value_iterator_t *it, void *ctx)
{
    (void)it;
    (void)ctx;
    check(false, "a refused request completed");
}

static void on_failure(rodbus_request_error_t error, void *ctx)
{
    (void)error;
    (void)ctx;
    check(false, "a refused request failed its callback");
}

static void add_points(rodbus_database_t *database, void *ctx)
{
    (void)ctx;
    rodbus_database_add_coil(database, 0, true);
}

static void on_transaction(rodbus_database_t *database, void *ctx)
{
    bool value = false;
    if (rodbus_database_get_coil(database, 0, &value) == RODBUS_PARAM_ERROR_OK && value) {
        add_to(ctx);
    }
}

// `released` counts how often the handler is, unless it's null. A server's task can release the handler
// later than the server is destroyed, so a counter for it lives until the runtime is destroyed.
static rodbus_write_handler_t write_handler(int *released)
{
    rodbus_write_handler_t handler = {NULL, NULL, NULL, NULL, released ? add_to : NULL, released};
    return handler;
}

// a map with one device
static rodbus_device_map_t *create_map(rodbus_device_t **device, int *released)
{
    rodbus_device_map_t *map = rodbus_device_map_create();
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_device_map_add_device(map, 1, write_handler(released), device), "add a device");
    rodbus_database_transaction_t transaction = {add_points, NULL, NULL};
    rodbus_device_transaction(*device, transaction);
    return map;
}

static rodbus_tcp_server_config_t *server_config(void)
{
    rodbus_tcp_server_config_t *config = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_tcp_server_config_create("127.0.0.1", 0, &config), "create a server's configuration");
    return config;
}

static rodbus_tcp_client_config_t *tcp_config(void)
{
    rodbus_tcp_client_config_t *config = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_tcp_client_config_create("127.0.0.1", PORT, &config), "create a client's configuration");
    return config;
}

// `released` counts how often the listener is
static rodbus_param_error_t create_client(rodbus_runtime_t *runtime, rodbus_client_t **client, int *released)
{
    rodbus_client_state_listener_t listener = {on_state, add_to, released};
    rodbus_tcp_client_config_t *config = tcp_config();
    rodbus_param_error_t err = rodbus_client_create_tcp(runtime, config, listener, client);
    // the client has its own copy
    rodbus_tcp_client_config_destroy(config);
    return err;
}

static rodbus_param_error_t start_server(rodbus_runtime_t *runtime, rodbus_device_map_t *map, rodbus_server_t **server)
{
    rodbus_tcp_server_config_t *config = server_config();
    rodbus_param_error_t err = rodbus_server_start_tcp(runtime, config, map, server);
    // the server has its own copy
    rodbus_tcp_server_config_destroy(config);
    return err;
}

static void test_client(rodbus_runtime_t *runtime)
{
    rodbus_client_t *client = NULL;
    int refused = 0;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(runtime, NULL, &refused), "a null output pointer");
    check(refused == 1, "a null output pointer releases the listener once");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(NULL, &client, &refused), "a null runtime");
    check(refused == 2, "a null runtime releases the listener once");
    rodbus_client_state_listener_t listener = {on_state, add_to, &refused};
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_client_create_tcp(runtime, NULL, listener, &client), "a null configuration");
    check(refused == 3, "a null configuration releases the listener once");
    rodbus_tcp_client_config_t *config = tcp_config();
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_client_create_tls(runtime, config, NULL, listener, &client), "a null TLS configuration");
    check(refused == 4, "a null TLS configuration releases the listener once");
    rodbus_tcp_client_config_destroy(config);
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, &client, &listeners_released), "create a client");

    rodbus_client_shutdown(client);
    rodbus_client_shutdown(client);
    rodbus_client_shutdown(NULL);
    rodbus_client_enable(client);
    rodbus_client_disable(client);
    rodbus_client_set_decode_level(client, rodbus_decode_level_nothing());

    int destroyed = 0;
    rodbus_bit_read_callback_t callback = {on_bits, on_failure, add_to, &destroyed};
    check_error(RODBUS_PARAM_ERROR_SHUTDOWN,
                rodbus_client_read_coils(client, rodbus_request_param_init(1, 1000), rodbus_address_range_init(0, 1), callback),
                "a request after a shutdown");
    check(destroyed == 1, "a refused request releases its callback once");
    rodbus_client_destroy(client);
}

static void check_transaction(rodbus_device_t *device, const char *what)
{
    int seen = 0;
    int released = 0;
    rodbus_database_transaction_t transaction = {on_transaction, add_to, &seen};
    rodbus_device_transaction(device, transaction);
    // once by the transaction, and once by its release
    check(seen == 2, what);
    transaction.ctx = &released;
    rodbus_device_transaction(NULL, transaction);
    check(released == 1, "a transaction on a null device doesn't run, and is released once");
}

// a refused call releases the handler it was given, once, and leaves the map as it was
static void test_device_map(void)
{
    int refused = 0;
    int released = 0;
    rodbus_device_t *device = NULL;
    rodbus_device_map_t *map = create_map(&device, &released);
    rodbus_device_t *other = NULL;
    check_error(RODBUS_PARAM_ERROR_DUPLICATE_UNIT_ID, rodbus_device_map_add_device(map, 1, write_handler(&refused), &other), "a duplicate unit ID");
    check(refused == 1, "a duplicate unit ID releases the handler once");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_device_map_add_device(NULL, 1, write_handler(&refused), &other), "a null map");
    check(refused == 2, "a null map releases the handler once");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_device_map_add_device(map, 2, write_handler(&refused), NULL), "a null output pointer");
    check(refused == 3, "a null output pointer releases the handler once");

    check(released == 0, "the map keeps the first handler");
    rodbus_device_map_destroy(map);
    check(released == 1, "a map that no server used releases its handler once");
    check_transaction(device, "a transaction without a map");
    rodbus_device_destroy(device);
}

// a handler written for 1.x, where the first field was whether the write succeeded, still compiles
static void test_write_results_of_1x(void)
{
    const rodbus_write_result_t refused = {false, RODBUS_MODBUS_EXCEPTION_ILLEGAL_DATA_VALUE, 0};
    check(refused.outcome == RODBUS_WRITE_OUTCOME_EXCEPTION, "false refuses the write");
    const rodbus_write_result_t succeeded = {true, RODBUS_MODBUS_EXCEPTION_UNKNOWN, 0};
    check(succeeded.outcome == RODBUS_WRITE_OUTCOME_HANDLED, "true stores nothing");
}

static void test_null_filter(rodbus_runtime_t *runtime)
{
    int released = 0;
    rodbus_device_t *device = NULL;
    rodbus_device_map_t *map = create_map(&device, &released);
    rodbus_tcp_server_config_t *config = server_config();
    rodbus_server_t *server = NULL;
    rodbus_tcp_server_config_set_filter(config, NULL);
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_server_start_tcp(runtime, config, map, &server), "a null filter");
    check(released == 1, "a start refused for its filter uses the map up");
    rodbus_device_map_destroy(map);
    rodbus_device_destroy(device);

    map = create_map(&device, NULL);
    rodbus_address_filter_t *filter = rodbus_address_filter_any();
    check_error(RODBUS_PARAM_ERROR_ADDRESS_FILTER_CONFLICT, rodbus_address_filter_add(filter, "127.0.0.1"), "an address for a filter that accepts any");
    rodbus_tcp_server_config_set_filter(config, filter);
    // the configuration has its own copy
    rodbus_address_filter_destroy(filter);
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_start_tcp(runtime, config, map, &server), "a filter after a null one");

    rodbus_server_destroy(server);
    rodbus_tcp_server_config_destroy(config);
    rodbus_device_map_destroy(map);
    rodbus_device_destroy(device);
}

static void test_server(rodbus_runtime_t *runtime, rodbus_device_map_t *map, rodbus_device_t *device)
{
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, start_server(runtime, map, &server), "start a server");
    const uint16_t port = rodbus_server_get_local_port(server);
    check(port != 0, "the server knows its port");
    check_transaction(device, "a transaction on a running server");
    rodbus_server_t *other = NULL;
    check_error(RODBUS_PARAM_ERROR_CONSUMED, start_server(runtime, map, &other), "a map that a server used up");

    rodbus_server_shutdown(server);
    rodbus_server_shutdown(server);
    rodbus_server_shutdown(NULL);
    rodbus_server_set_decode_level(server, rodbus_decode_level_nothing());
    check(rodbus_server_get_local_port(server) == port, "a server that shut down knows its port");
    check_transaction(device, "a transaction after a shutdown");
    rodbus_server_destroy(server);
}

static void test_rtu_server(rodbus_runtime_t *runtime)
{
    rodbus_device_t *device = NULL;
    rodbus_device_map_t *map = create_map(&device, NULL);
    rodbus_rtu_server_config_t *config = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_rtu_server_config_create("no-such-port", rodbus_serial_settings_init(), &config), "create an RTU configuration");
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_start_rtu(runtime, config, map, &server), "start an RTU server");
    check(rodbus_server_get_local_port(server) == 0, "an RTU server has no TCP port");
    rodbus_server_t *other = NULL;
    check_error(RODBUS_PARAM_ERROR_CONSUMED, rodbus_server_start_rtu(runtime, config, map, &other), "a map that an RTU server used up");
    rodbus_rtu_server_config_destroy(config);
    rodbus_device_map_destroy(map);
    rodbus_server_destroy(server);
    rodbus_device_destroy(device);
}

static void test_runtime_shutdown(rodbus_runtime_t *runtime)
{
    rodbus_client_t *client = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, &client, &listeners_released), "create a client");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_runtime_shutdown(runtime), "shut down the runtime");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_runtime_shutdown(runtime), "shut down the runtime again");

    int destroyed = 0;
    rodbus_bit_read_callback_t callback = {on_bits, on_failure, add_to, &destroyed};
    check_error(RODBUS_PARAM_ERROR_SHUTDOWN,
                rodbus_client_read_coils(client, rodbus_request_param_init(1, 1000), rodbus_address_range_init(0, 1), callback),
                "a request after a runtime shutdown");
    check(destroyed == 1, "a request refused by a stopped runtime releases its callback once");
    rodbus_client_enable(client);
    rodbus_client_shutdown(client);
    rodbus_client_destroy(client);

    client = NULL;
    check_error(RODBUS_PARAM_ERROR_RUNTIME_DESTROYED, create_client(runtime, &client, &listeners_released), "create a client on a stopped runtime");
}

// 0xFC is an accented letter in a common code page of Windows, and never part of UTF-8
#define NOT_UTF8 "\xFC"

static void check_identity(rodbus_param_error_t expected, const char *certificate, const char *key, const char *password, const char *what)
{
    rodbus_tls_identity_files_t identity = rodbus_tls_identity_files_init_with_password(certificate, key, password);
    rodbus_tls_client_config_t *client = NULL;
    check_error(expected, rodbus_tls_client_config_trust_ca("test.com", "", identity, RODBUS_MIN_TLS_VERSION_V12, &client), what);
    rodbus_tls_server_config_t *server = NULL;
    check_error(expected, rodbus_tls_server_config_trust_ca("", identity, RODBUS_MIN_TLS_VERSION_V12, &server), what);
}

// the text of a configuration is checked when it's created
static void test_config_text(void)
{
    const rodbus_serial_settings_t serial = rodbus_serial_settings_init();
    rodbus_tcp_client_config_t *tcp = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_tcp_client_config_create(NULL, PORT, &tcp), "a null host");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tcp_client_config_create(NOT_UTF8, PORT, &tcp), "a host");
    check_error(RODBUS_PARAM_ERROR_INVALID_HOST, rodbus_tcp_client_config_create("127.0.0.1:502", PORT, &tcp), "a host with a port");
    rodbus_rtu_client_config_t *rtu = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_rtu_client_config_create(NULL, serial, &rtu), "a null path");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_rtu_client_config_create(NOT_UTF8, serial, &rtu), "the path of a client's port");

    rodbus_tcp_server_config_t *tcp_server = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_tcp_server_config_create(NULL, 0, &tcp_server), "a null address");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tcp_server_config_create(NOT_UTF8, 0, &tcp_server), "an address");
    check_error(RODBUS_PARAM_ERROR_INVALID_IP_ADDRESS, rodbus_tcp_server_config_create("localhost", 0, &tcp_server), "a host name as an address");
    check_error(RODBUS_PARAM_ERROR_INVALID_IP_ADDRESS, rodbus_tcp_server_config_create("[::1]", 0, &tcp_server), "an address in brackets");
    check_error(RODBUS_PARAM_ERROR_INVALID_IP_ADDRESS, rodbus_tcp_server_config_create("fe80::1%eth0", 0, &tcp_server), "a scope that isn't a number");
    // without its scope, a link-local address can't be bound
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_tcp_server_config_create("fe80::1%3", 0, &tcp_server), "an address with a scope");
    rodbus_tcp_server_config_destroy(tcp_server);
    rodbus_rtu_server_config_t *rtu_server = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_rtu_server_config_create(NULL, serial, &rtu_server), "a null path of a server's port");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_rtu_server_config_create(NOT_UTF8, serial, &rtu_server), "the path of a server's port");
    rodbus_address_filter_t *filter = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_address_filter_create(NOT_UTF8, &filter), "an address filter");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_address_filter_create("127.0.0.1", &filter), "create an address filter");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_address_filter_add(filter, NOT_UTF8), "an address added to a filter");
    rodbus_address_filter_destroy(filter);

    const rodbus_min_tls_version_t v12 = RODBUS_MIN_TLS_VERSION_V12;
    const rodbus_tls_identity_files_t empty = rodbus_tls_identity_files_init("", "");
    rodbus_tls_client_config_t *client = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_client_config_trust_ca(NOT_UTF8, "", empty, v12, &client), "a server name");
    check_error(RODBUS_PARAM_ERROR_INVALID_SERVER_NAME, rodbus_tls_client_config_trust_ca("not a name", "", empty, v12, &client), "a bad server name");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_client_config_trust_ca("test.com", NOT_UTF8, empty, v12, &client), "a client's CA certificate");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_client_config_trust_ca_any_name(NOT_UTF8, empty, v12, &client), "a client's CA certificate");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_client_config_pin_certificate(NOT_UTF8, empty, v12, &client), "a pinned server certificate");
    rodbus_tls_server_config_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_server_config_trust_ca(NOT_UTF8, empty, v12, &server), "a server's CA certificate");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tls_server_config_pin_certificate(NOT_UTF8, empty, v12, &server), "a pinned client certificate");

    check_identity(RODBUS_PARAM_ERROR_NULL_PARAMETER, NULL, "", "", "a null certificate");
    check_identity(RODBUS_PARAM_ERROR_NULL_PARAMETER, "", NULL, "", "a null key");
    check_identity(RODBUS_PARAM_ERROR_NULL_PARAMETER, "", "", NULL, "a null password");
    check_identity(RODBUS_PARAM_ERROR_INVALID_UTF8, NOT_UTF8, "", "", "the path of a certificate");
    check_identity(RODBUS_PARAM_ERROR_INVALID_UTF8, "", NOT_UTF8, "", "the path of a key");
    check_identity(RODBUS_PARAM_ERROR_INVALID_UTF8, "", "", NOT_UTF8, "a password");
}

static rodbus_runtime_t *create_runtime(void)
{
    rodbus_runtime_t *runtime = NULL;
    rodbus_runtime_config_t config = rodbus_runtime_config_init();
    config.num_core_threads = 2;
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_runtime_create(config, &runtime), "create a runtime");
    return runtime;
}

int main(void)
{
    int released = 0;
    rodbus_device_t *device = NULL;
    rodbus_device_map_t *map = create_map(&device, &released);

    test_config_text();
    test_write_results_of_1x();
    test_device_map();
    rodbus_runtime_t *runtime = create_runtime();
    test_client(runtime);
    test_runtime_shutdown(runtime);
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_RUNTIME_DESTROYED, start_server(runtime, map, &server), "start a server on a stopped runtime");
    rodbus_runtime_destroy(runtime);

    // the refused start used the map up
    runtime = create_runtime();
    check(released == 1, "a refused start releases the handler once");
    check_error(RODBUS_PARAM_ERROR_CONSUMED, start_server(runtime, map, &server), "a map that a refused start used up");
    rodbus_device_map_destroy(map);
    rodbus_device_destroy(device);

    released = 0;
    map = create_map(&device, &released);
    test_server(runtime, map, device);
    rodbus_device_t *other = NULL;
    int refused = 0;
    check_error(RODBUS_PARAM_ERROR_CONSUMED, rodbus_device_map_add_device(map, 2, write_handler(&refused), &other), "add a device to a used map");
    check(refused == 1, "a used map releases the handler once");
    rodbus_device_map_destroy(map);
    test_null_filter(runtime);
    test_rtu_server(runtime);
    // returns once the runtime's tasks have ended
    rodbus_runtime_destroy(runtime);
    check(released == 1, "a server releases its handler once");
    rodbus_device_destroy(device);

    printf("lifecycle test passed\n");
    return 0;
}
