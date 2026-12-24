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
static void on_port_state(rodbus_port_state_t state, void *ctx) {}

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

// `released` counts how often the listener is
static rodbus_param_error_t create_client(rodbus_runtime_t *runtime, const char *host, rodbus_client_channel_t **channel, int *released)
{
    rodbus_client_state_listener_t listener = {on_state, add_to, released};
    return rodbus_client_channel_create_tcp(runtime, host, PORT, 1, rodbus_retry_strategy_init(), rodbus_decode_level_nothing(), listener, channel);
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
    rodbus_client_channel_t *channel = NULL;
    int refused = 0;
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(runtime, NULL, &channel, &refused), "a null host");
    check(refused == 1, "a null host releases the listener once");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(runtime, "127.0.0.1", NULL, &refused), "a null output pointer");
    check(refused == 2, "a null output pointer releases the listener once");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(NULL, "127.0.0.1", &channel, &refused), "a null runtime");
    check(refused == 3, "a null runtime releases the listener once");
    rodbus_client_state_listener_t listener = {on_state, add_to, &refused};
    rodbus_tls_client_config_t tls = rodbus_tls_client_config_init("test.com", NULL, "", "", "");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER,
                rodbus_client_channel_create_tls(runtime, "127.0.0.1", PORT, 1, rodbus_retry_strategy_init(), tls, rodbus_decode_level_nothing(), listener, &channel),
                "a null string in a struct");
    check(refused == 4, "a null string in a struct releases the listener once");
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, "127.0.0.1", &channel, &listeners_released), "create a client");

    rodbus_client_channel_shutdown(channel);
    rodbus_client_channel_shutdown(channel);
    rodbus_client_channel_shutdown(NULL);
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_client_channel_enable(channel), "enable after a shutdown");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_client_channel_set_decode_level(channel, rodbus_decode_level_nothing()), "set a level after a shutdown");

    int destroyed = 0;
    rodbus_bit_read_callback_t callback = {on_bits, on_failure, add_to, &destroyed};
    check_error(RODBUS_PARAM_ERROR_SHUTDOWN,
                rodbus_client_channel_read_coils(channel, rodbus_request_param_init(1, 1000), rodbus_address_range_init(0, 1), callback),
                "a request after a shutdown");
    check(destroyed == 1, "a refused request releases its callback once");
    rodbus_client_channel_destroy(channel);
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
    rodbus_client_channel_t *channel = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, "127.0.0.1", &channel, &listeners_released), "create a client");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_runtime_shutdown(runtime), "shut down the runtime");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_runtime_shutdown(runtime), "shut down the runtime again");

    int destroyed = 0;
    rodbus_bit_read_callback_t callback = {on_bits, on_failure, add_to, &destroyed};
    check_error(RODBUS_PARAM_ERROR_SHUTDOWN,
                rodbus_client_channel_read_coils(channel, rodbus_request_param_init(1, 1000), rodbus_address_range_init(0, 1), callback),
                "a request after a runtime shutdown");
    check(destroyed == 1, "a request refused by a stopped runtime releases its callback once");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_client_channel_enable(channel), "enable after a runtime shutdown");
    rodbus_client_channel_shutdown(channel);
    rodbus_client_channel_destroy(channel);

    channel = NULL;
    check_error(RODBUS_PARAM_ERROR_RUNTIME_DESTROYED, create_client(runtime, "127.0.0.1", &channel, &listeners_released), "create a client on a stopped runtime");
}

// 0xFC is an accented letter in a common code page of Windows, and never part of UTF-8
#define NOT_UTF8 "\xFC"

static void check_tls_server(rodbus_runtime_t *runtime, rodbus_device_map_t *map, rodbus_tls_server_config_t config, const char *what)
{
    rodbus_server_t *server = NULL;
    rodbus_address_filter_t *filter = rodbus_address_filter_any();
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8,
                rodbus_server_create_tls(runtime, "127.0.0.1", PORT, filter, 1, map, config, rodbus_decode_level_nothing(), &server), what);
    rodbus_address_filter_destroy(filter);
}

static void check_tls_client(rodbus_runtime_t *runtime, const char *host, rodbus_tls_client_config_t config, const char *what)
{
    int released = 0;
    rodbus_client_channel_t *channel = NULL;
    rodbus_client_state_listener_t listener = {on_state, add_to, &released};
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8,
                rodbus_client_channel_create_tls(runtime, host, PORT, 1, rodbus_retry_strategy_init(), config, rodbus_decode_level_nothing(), listener, &channel),
                what);
    check(released == 1, "a refused TLS client releases its listener once");
}

static void test_not_utf8(rodbus_runtime_t *runtime, rodbus_device_map_t *map)
{
    int released = 0;
    rodbus_client_channel_t *channel = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8, create_client(runtime, NOT_UTF8, &channel, &released), "a host");
    check(released == 1, "a refused host releases the listener once");
    rodbus_port_state_listener_t port_listener = {on_port_state, add_to, &released};
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8,
                rodbus_client_channel_create_rtu(runtime, NOT_UTF8, rodbus_serial_port_settings_init(), 1, rodbus_retry_strategy_init(),
                                                 rodbus_decode_level_nothing(), port_listener, &channel),
                "the path of a client's port");
    check(released == 2, "a refused port releases the listener once");

    check_tls_client(runtime, NOT_UTF8, rodbus_tls_client_config_init("", "", "", "", ""), "the host of a TLS client");
    check_tls_client(runtime, "127.0.0.1", rodbus_tls_client_config_init(NOT_UTF8, "", "", "", ""), "the DNS name of a client");
    check_tls_client(runtime, "127.0.0.1", rodbus_tls_client_config_init("", NOT_UTF8, "", "", ""), "the path of a client's CA certificate");
    check_tls_client(runtime, "127.0.0.1", rodbus_tls_client_config_init("", "", NOT_UTF8, "", ""), "the path of a client's certificate");
    check_tls_client(runtime, "127.0.0.1", rodbus_tls_client_config_init("", "", "", NOT_UTF8, ""), "the path of a client's key");
    check_tls_client(runtime, "127.0.0.1", rodbus_tls_client_config_init("", "", "", "", NOT_UTF8), "the password of a client");
    // a self-signed client doesn't use its DNS name
    rodbus_tls_client_config_t self_signed = rodbus_tls_client_config_init(NOT_UTF8, "", "", "", "");
    self_signed.certificate_mode = RODBUS_CERTIFICATE_MODE_SELF_SIGNED;
    check_tls_client(runtime, "127.0.0.1", self_signed, "the DNS name of a self-signed client");

    rodbus_server_t *server = NULL;
    check_error(RODBUS_PARAM_ERROR_INVALID_UTF8,
                rodbus_server_create_rtu(runtime, NOT_UTF8, rodbus_serial_port_settings_init(), rodbus_retry_strategy_init(), map, rodbus_decode_level_nothing(),
                                         &server),
                "the path of a server's port");
    check_tls_server(runtime, map, rodbus_tls_server_config_init(NOT_UTF8, "", "", ""), "the path of a server's CA certificate");
    check_tls_server(runtime, map, rodbus_tls_server_config_init("", NOT_UTF8, "", ""), "the path of a server's certificate");
    check_tls_server(runtime, map, rodbus_tls_server_config_init("", "", NOT_UTF8, ""), "the path of a server's key");
    check_tls_server(runtime, map, rodbus_tls_server_config_init("", "", "", NOT_UTF8), "the password of a server");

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
