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

static void on_state(rodbus_client_state_t state, void *ctx) {}

// a refused request reports nothing else
static void on_bits(rodbus_bit_value_iterator_t *it, void *ctx)
{
    check(false, "a refused request completed");
}

static void on_failure(rodbus_request_error_t error, void *ctx)
{
    check(false, "a refused request failed its callback");
}

static void configure(rodbus_database_t *database, void *ctx)
{
    rodbus_database_add_coil(database, 0, true);
}

static void on_update(rodbus_database_t *database, void *ctx)
{
    bool value = false;
    if (rodbus_database_get_coil(database, 0, &value) == RODBUS_PARAM_ERROR_OK && value) {
        add_to(ctx);
    }
}

// a null callback in it stands for a request the device doesn't support
static rodbus_write_handler_t write_handler(void)
{
    rodbus_write_handler_t handler = {NULL, NULL, NULL, NULL, NULL, NULL};
    return handler;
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

static rodbus_param_error_t create_server(rodbus_runtime_t *runtime, rodbus_device_map_t *map, rodbus_server_t **server)
{
    rodbus_address_filter_t *filter = rodbus_address_filter_any();
    rodbus_param_error_t err = rodbus_server_create_tcp(runtime, "127.0.0.1", PORT, filter, 1, map, rodbus_decode_level_nothing(), server);
    rodbus_address_filter_destroy(filter);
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

static void test_server(rodbus_runtime_t *runtime, rodbus_device_map_t *map)
{
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, create_server(runtime, map, &server), "create a server");
    int updated = 0;
    rodbus_database_callback_t update = {on_update, NULL, &updated};
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_update_database(server, 1, update), "update the database");
    check(updated == 1, "the update sees the database");

    rodbus_server_shutdown(server);
    rodbus_server_shutdown(server);
    rodbus_server_shutdown(NULL);
    check_error(RODBUS_PARAM_ERROR_SHUTDOWN, rodbus_server_update_database(server, 1, update), "update the database after a shutdown");
    check(updated == 1, "a refused update doesn't run");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_set_decode_level(server, rodbus_decode_level_nothing()), "set a level after a shutdown");
    rodbus_server_destroy(server);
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
    const rodbus_serial_port_settings_t serial = rodbus_serial_port_settings_init();
    rodbus_tcp_client_config_t *tcp = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_tcp_client_config_create(NULL, PORT, &tcp), "a null host");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_tcp_client_config_create(NOT_UTF8, PORT, &tcp), "a host");
    rodbus_rtu_client_config_t *rtu = NULL;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, rodbus_rtu_client_config_create(NULL, serial, &rtu), "a null path");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_rtu_client_config_create(NOT_UTF8, serial, &rtu), "the path of a client's port");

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

static void test_not_utf8(rodbus_runtime_t *runtime, rodbus_device_map_t *map)
{
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8,
                rodbus_server_create_rtu(runtime, NOT_UTF8, rodbus_serial_port_settings_init(), rodbus_retry_strategy_init(), map, rodbus_decode_level_nothing(),
                                         &server),
                "the path of a server's port");

    rodbus_address_filter_t *filter = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_address_filter_create(NOT_UTF8, &filter), "an address filter");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_address_filter_create("127.0.0.1", &filter), "create an address filter");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_server_create_tcp(runtime, NOT_UTF8, PORT, filter, 1, map, rodbus_decode_level_nothing(), &server),
                "the address of a server");
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, rodbus_address_filter_add(filter, NOT_UTF8), "an address added to a filter");
    rodbus_address_filter_destroy(filter);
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
    rodbus_runtime_t *runtime = create_runtime();
    rodbus_device_map_t *map = rodbus_device_map_create();
    rodbus_database_callback_t configure_map = {configure, NULL, NULL};
    check(rodbus_device_map_add_endpoint(map, 1, write_handler(), configure_map), "add an endpoint");

    test_client(runtime);
    test_config_text();
    test_not_utf8(runtime, map);
    test_runtime_shutdown(runtime);
    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_RUNTIME_DESTROYED, create_server(runtime, map, &server), "create a server on a stopped runtime");
    rodbus_runtime_destroy(runtime);

    // the refused server left the map as it was
    runtime = create_runtime();
    test_server(runtime, map);
    rodbus_device_map_destroy(map);
    rodbus_runtime_destroy(runtime);

    printf("lifecycle test passed\n");
    return 0;
}
