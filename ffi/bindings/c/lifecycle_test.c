// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// Shutting an object down doesn't free it, it can be used afterwards, and null arguments are errors.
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

static void on_state(rodbus_client_state_t state, void *ctx) {}
static void on_bits(rodbus_bit_value_iterator_t *it, void *ctx) {}
static void on_failure(rodbus_request_error_t error, void *ctx) {}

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

static rodbus_param_error_t create_client(rodbus_runtime_t *runtime, const char *host, rodbus_client_channel_t **channel)
{
    rodbus_client_state_listener_t listener = {on_state, NULL, NULL};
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
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(runtime, NULL, &channel), "a null host");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(runtime, "127.0.0.1", NULL), "a null output pointer");
    check_error(RODBUS_PARAM_ERROR_NULL_PARAMETER, create_client(NULL, "127.0.0.1", &channel), "a null runtime");
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, "127.0.0.1", &channel), "create a client");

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
    rodbus_server_shutdown(server);
    rodbus_server_shutdown(server);
    rodbus_server_shutdown(NULL);

    int updated = 0;
    rodbus_database_callback_t update = {on_update, NULL, &updated};
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_update_database(server, 1, update), "update the database after a shutdown");
    check(updated == 1, "the update sees the database");
    check_error(RODBUS_PARAM_ERROR_OK, rodbus_server_set_decode_level(server, rodbus_decode_level_nothing()), "set a level after a shutdown");
    rodbus_server_destroy(server);
}

static void test_runtime_shutdown(rodbus_runtime_t *runtime)
{
    rodbus_client_channel_t *channel = NULL;
    check_error(RODBUS_PARAM_ERROR_OK, create_client(runtime, "127.0.0.1", &channel), "create a client");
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
    check_error(RODBUS_PARAM_ERROR_RUNTIME_DESTROYED, create_client(runtime, "127.0.0.1", &channel), "create a client on a stopped runtime");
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
