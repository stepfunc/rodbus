// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// A client reads from and writes to a server: each kind of request carries its indexes and values both
// ways. Run by ctest.

#include "rodbus.h"

#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
#else
#include <pthread.h>
#include <time.h>
#endif

#define UNIT_ID 7
// a request fails with a timeout before the test stops waiting for it
#define REQUEST_TIMEOUT_MS 20000
#define WAIT_SECONDS 30
#define TEXT_SIZE 512

// every table has the points 300 to 306, with values of its own, so a lost start index, swapped
// values and the wrong table all show
#define FIRST_POINT 300
#define NUM_POINTS 7
static const bool coils[NUM_POINTS] = {false, true, true, false, false, false, true};
static const bool discrete_inputs[NUM_POINTS] = {true, false, false, true, false, false, false};
static const uint16_t holding_registers[NUM_POINTS] = {7, 1, 0x0203, 0xFFFF, 0, 0, 0};
static const uint16_t input_registers[NUM_POINTS] = {8, 0xCAFE, 0, 2, 0, 0, 0};

static void check(bool condition, const char *what)
{
    if (!condition) {
        printf("check failed: %s\n", what);
        exit(1);
    }
}

static void check_ok(rodbus_param_error_t error, const char *what)
{
    if (error != RODBUS_PARAM_ERROR_OK) {
        printf("%s: %s\n", what, rodbus_param_error_to_string(error));
        exit(1);
    }
}

static void check_text(const char *expected, const char *actual, const char *what)
{
    if (strcmp(expected, actual) != 0) {
        printf("%s: expected \"%s\", got \"%s\"\n", what, expected, actual);
        exit(1);
    }
}

// `text` holds TEXT_SIZE characters
static void append(char *text, const char *format, ...)
{
    const size_t length = strlen(text);
    va_list args;
    va_start(args, format);
    vsnprintf(text + length, TEXT_SIZE - length, format, args);
    va_end(args);
}

static void append_bits(char *text, rodbus_bit_value_iterator_t *it)
{
    rodbus_bit_value_t *bit = NULL;
    while ((bit = rodbus_bit_value_iterator_next(it))) {
        append(text, " %u=%u", bit->index, bit->value);
    }
}

static void append_registers(char *text, rodbus_register_value_iterator_t *it)
{
    rodbus_register_value_t *reg = NULL;
    while ((reg = rodbus_register_value_iterator_next(it))) {
        append(text, " %u=%u", reg->index, reg->value);
    }
}

// What the test waits for, one thing at a time: the connection, or the answer to a request. A callback
// sets it on a thread of the runtime. The lock guards it.
static bool done = false;
static rodbus_request_error_t answer_error = RODBUS_REQUEST_ERROR_OK;
static char answer_values[TEXT_SIZE] = "";

// C has no lock and condition variable that every compiler supports, so these are the platform's
#ifdef _WIN32
static SRWLOCK lock = SRWLOCK_INIT;
static CONDITION_VARIABLE changed = CONDITION_VARIABLE_INIT;

static void lock_answer(void) { AcquireSRWLockExclusive(&lock); }
static void unlock_answer(void) { ReleaseSRWLockExclusive(&lock); }
static void notify(void) { WakeConditionVariable(&changed); }

// with the lock held, wait until done or out of time
static void wait_until_done(void)
{
    while (!done && SleepConditionVariableSRW(&changed, &lock, WAIT_SECONDS * 1000, 0)) {
    }
}
#else
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t changed = PTHREAD_COND_INITIALIZER;

static void lock_answer(void) { pthread_mutex_lock(&lock); }
static void unlock_answer(void) { pthread_mutex_unlock(&lock); }
static void notify(void) { pthread_cond_signal(&changed); }

// with the lock held, wait until done or out of time
static void wait_until_done(void)
{
    struct timespec deadline;
    timespec_get(&deadline, TIME_UTC);
    deadline.tv_sec += WAIT_SECONDS;
    while (!done && pthread_cond_timedwait(&changed, &lock, &deadline) == 0) {
    }
}
#endif

static void finish(rodbus_request_error_t error, const char *values)
{
    lock_answer();
    done = true;
    answer_error = error;
    snprintf(answer_values, sizeof(answer_values), "%s", values);
    notify();
    unlock_answer();
}

// wait for the callback, check what it got, and get ready for the next one
static void check_answer(rodbus_request_error_t error, const char *values, const char *what)
{
    lock_answer();
    wait_until_done();
    if (!done) {
        printf("%s: no answer in time\n", what);
        exit(1);
    }
    if (answer_error != error) {
        printf("%s: expected %s, got %s\n", what, rodbus_request_error_to_string(error), rodbus_request_error_to_string(answer_error));
        exit(1);
    }
    check_text(values, answer_values, what);
    done = false;
    unlock_answer();
}

static void on_state(rodbus_client_state_t state, void *ctx)
{
    (void)ctx;
    if (state == RODBUS_CLIENT_STATE_CONNECTED) {
        finish(RODBUS_REQUEST_ERROR_OK, "");
    }
}

static void on_bits(rodbus_bit_value_iterator_t *it, void *ctx)
{
    (void)ctx;
    char values[TEXT_SIZE] = "";
    append_bits(values, it);
    finish(RODBUS_REQUEST_ERROR_OK, values);
}

static void on_registers(rodbus_register_value_iterator_t *it, void *ctx)
{
    (void)ctx;
    char values[TEXT_SIZE] = "";
    append_registers(values, it);
    finish(RODBUS_REQUEST_ERROR_OK, values);
}

static void on_written(rodbus_nothing_t nothing, void *ctx)
{
    (void)nothing;
    (void)ctx;
    finish(RODBUS_REQUEST_ERROR_OK, "");
}

static void on_failure(rodbus_request_error_t error, void *ctx)
{
    (void)ctx;
    finish(error, "");
}

// each callback of the write handler adds what it received to the text in `ctx`, and has the server store it
static rodbus_write_result_t on_write_single_coil(uint16_t index, bool value, rodbus_database_t *database, void *ctx)
{
    (void)database;
    append(ctx, "coil %u=%u\n", index, value);
    return rodbus_write_result_store();
}

static rodbus_write_result_t on_write_single_register(uint16_t index, uint16_t value, rodbus_database_t *database, void *ctx)
{
    (void)database;
    append(ctx, "register %u=%u\n", index, value);
    return rodbus_write_result_store();
}

static rodbus_write_result_t on_write_multiple_coils(uint16_t start, rodbus_bit_value_iterator_t *it, rodbus_database_t *database, void *ctx)
{
    (void)database;
    append(ctx, "coils from %u:", start);
    append_bits(ctx, it);
    append(ctx, "\n");
    return rodbus_write_result_store();
}

static rodbus_write_result_t on_write_multiple_registers(uint16_t start, rodbus_register_value_iterator_t *it, rodbus_database_t *database, void *ctx)
{
    (void)database;
    append(ctx, "registers from %u:", start);
    append_registers(ctx, it);
    append(ctx, "\n");
    return rodbus_write_result_store();
}

static void add_points(rodbus_database_t *database, void *ctx)
{
    (void)ctx;
    for (uint16_t i = 0; i < NUM_POINTS; ++i) {
        const uint16_t index = (uint16_t)(FIRST_POINT + i);
        check(rodbus_database_add_coil(database, index, coils[i]), "add a coil");
        check(rodbus_database_add_discrete_input(database, index, discrete_inputs[i]), "add a discrete input");
        check(rodbus_database_add_holding_register(database, index, holding_registers[i]), "add a holding register");
        check(rodbus_database_add_input_register(database, index, input_registers[i]), "add an input register");
    }
}

// add the values of all the points to the text in `ctx`, one line for each table
static void read_points(rodbus_database_t *database, void *ctx)
{
    const uint16_t end = FIRST_POINT + NUM_POINTS;
    bool bit = false;
    uint16_t value = 0;
    append(ctx, "coils");
    for (uint16_t i = FIRST_POINT; i < end; ++i) {
        check_ok(rodbus_database_get_coil(database, i, &bit), "get a coil");
        append(ctx, " %u", bit);
    }
    append(ctx, "\ndiscrete inputs");
    for (uint16_t i = FIRST_POINT; i < end; ++i) {
        check_ok(rodbus_database_get_discrete_input(database, i, &bit), "get a discrete input");
        append(ctx, " %u", bit);
    }
    append(ctx, "\nholding registers");
    for (uint16_t i = FIRST_POINT; i < end; ++i) {
        check_ok(rodbus_database_get_holding_register(database, i, &value), "get a holding register");
        append(ctx, " %u", value);
    }
    append(ctx, "\ninput registers");
    for (uint16_t i = FIRST_POINT; i < end; ++i) {
        check_ok(rodbus_database_get_input_register(database, i, &value), "get an input register");
        append(ctx, " %u", value);
    }
}

static void test_reads(rodbus_client_t *client)
{
    const rodbus_request_param_t param = rodbus_request_param_init(UNIT_ID, REQUEST_TIMEOUT_MS);
    const rodbus_address_range_t range = rodbus_address_range_init(301, 3);
    // the last point, and one that doesn't exist
    const rodbus_address_range_t past_end = rodbus_address_range_init(306, 2);
    const rodbus_bit_read_callback_t bits = {on_bits, on_failure, NULL, NULL};
    const rodbus_register_read_callback_t registers = {on_registers, on_failure, NULL, NULL};

    check_ok(rodbus_client_read_coils(client, param, range, bits), "read coils");
    check_answer(RODBUS_REQUEST_ERROR_OK, " 301=1 302=1 303=0", "read coils");
    check_ok(rodbus_client_read_discrete_inputs(client, param, range, bits), "read discrete inputs");
    check_answer(RODBUS_REQUEST_ERROR_OK, " 301=0 302=0 303=1", "read discrete inputs");
    check_ok(rodbus_client_read_holding_registers(client, param, range, registers), "read holding registers");
    check_answer(RODBUS_REQUEST_ERROR_OK, " 301=1 302=515 303=65535", "read holding registers");
    check_ok(rodbus_client_read_input_registers(client, param, range, registers), "read input registers");
    check_answer(RODBUS_REQUEST_ERROR_OK, " 301=51966 302=0 303=2", "read input registers");

    check_ok(rodbus_client_read_coils(client, param, past_end, bits), "read a missing coil");
    check_answer(RODBUS_REQUEST_ERROR_MODBUS_EXCEPTION_ILLEGAL_DATA_ADDRESS, "", "read a missing coil");
    check_ok(rodbus_client_read_holding_registers(client, param, past_end, registers), "read a missing register");
    check_answer(RODBUS_REQUEST_ERROR_MODBUS_EXCEPTION_ILLEGAL_DATA_ADDRESS, "", "read a missing register");
}

// each write changes every point it names
static void test_writes(rodbus_client_t *client)
{
    const rodbus_request_param_t param = rodbus_request_param_init(UNIT_ID, REQUEST_TIMEOUT_MS);
    const rodbus_write_callback_t written = {on_written, on_failure, NULL, NULL};

    check_ok(rodbus_client_write_single_coil(client, param, rodbus_bit_value_init(303, true), written), "write a coil");
    check_answer(RODBUS_REQUEST_ERROR_OK, "", "write a coil");
    check_ok(rodbus_client_write_single_register(client, param, rodbus_register_value_init(302, 0xBEEF), written), "write a register");
    check_answer(RODBUS_REQUEST_ERROR_OK, "", "write a register");

    rodbus_bit_list_t *bits = rodbus_bit_list_create(3);
    rodbus_bit_list_add(bits, true);
    rodbus_bit_list_add(bits, true);
    rodbus_bit_list_add(bits, false);
    check_ok(rodbus_client_write_multiple_coils(client, param, 304, bits, written), "write coils");
    // the request has its own copy
    rodbus_bit_list_destroy(bits);
    check_answer(RODBUS_REQUEST_ERROR_OK, "", "write coils");

    rodbus_register_list_t *registers = rodbus_register_list_create(3);
    rodbus_register_list_add(registers, 0xCAFE);
    rodbus_register_list_add(registers, 21);
    rodbus_register_list_add(registers, 0xFFFF);
    check_ok(rodbus_client_write_multiple_registers(client, param, 304, registers, written), "write registers");
    rodbus_register_list_destroy(registers);
    check_answer(RODBUS_REQUEST_ERROR_OK, "", "write registers");
}

int main(void)
{
    // the device's lock guards it: the write handler runs with the device locked
    char received[TEXT_SIZE] = "";

    rodbus_runtime_t *runtime = NULL;
    rodbus_runtime_config_t runtime_config = rodbus_runtime_config_init();
    runtime_config.num_core_threads = 2;
    check_ok(rodbus_runtime_create(runtime_config, &runtime), "create a runtime");

    rodbus_device_map_t *map = rodbus_device_map_create();
    rodbus_device_t *device = NULL;
    const rodbus_write_handler_t handler = {
        on_write_single_coil, on_write_single_register, on_write_multiple_coils, on_write_multiple_registers, NULL, received,
    };
    check_ok(rodbus_device_map_add_device(map, UNIT_ID, handler, &device), "add a device");
    const rodbus_database_transaction_t add = {add_points, NULL, NULL};
    check_ok(rodbus_device_transaction(device, add), "add points");
    rodbus_tcp_server_config_t *server_config = NULL;
    check_ok(rodbus_tcp_server_config_create("127.0.0.1", 0, &server_config), "create a server's configuration");
    rodbus_server_t *server = NULL;
    check_ok(rodbus_server_start_tcp(runtime, server_config, map, &server), "start a server");

    rodbus_tcp_client_config_t *client_config = NULL;
    check_ok(rodbus_tcp_client_config_create("127.0.0.1", rodbus_server_get_local_port(server), &client_config), "create a client's configuration");
    const rodbus_client_state_listener_t listener = {on_state, NULL, NULL};
    rodbus_client_t *client = NULL;
    check_ok(rodbus_client_create_tcp(runtime, client_config, listener, &client), "create a client");
    rodbus_client_enable(client);
    check_answer(RODBUS_REQUEST_ERROR_OK, "", "connect");

    test_reads(client);
    test_writes(client);

    char points[TEXT_SIZE] = "";
    const rodbus_database_transaction_t read = {read_points, NULL, points};
    check_ok(rodbus_device_transaction(device, read), "read the points");
    check_text("coils 0 1 1 1 1 1 0\n"
               "discrete inputs 1 0 0 1 0 0 0\n"
               "holding registers 7 1 48879 65535 51966 21 65535\n"
               "input registers 8 51966 0 2 0 0 0",
               points, "the server's points");
    check_text("coil 303=1\n"
               "register 302=48879\n"
               "coils from 304: 304=1 305=1 306=0\n"
               "registers from 304: 304=51966 305=21 306=65535\n",
               received, "the write handler");

    rodbus_client_destroy(client);
    rodbus_tcp_client_config_destroy(client_config);
    rodbus_server_destroy(server);
    rodbus_tcp_server_config_destroy(server_config);
    rodbus_device_destroy(device);
    rodbus_device_map_destroy(map);
    rodbus_runtime_destroy(runtime);

    printf("integration test passed\n");
    return 0;
}
