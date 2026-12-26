// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// A callback that throws or isn't written answers for itself instead of ending the process, a null
// interface is refused, and a client can be used after its shutdown. Run by ctest. Each wait is bounded.

#include "rodbus.h"
#include "rodbus.hpp"

#include <chrono>
#include <future>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>

namespace {

const auto wait_timeout = std::chrono::seconds(10);

void check(bool condition, const std::string &what)
{
    if (!condition) {
        throw std::runtime_error("check failed: " + what);
    }
}

template <class T> T wait_for(std::future<T> &future, const std::string &what)
{
    check(future.wait_for(wait_timeout) == std::future_status::ready, what + " in time");
    return future.get();
}

class ThrowingHandler : public rodbus::WriteHandler {
    rodbus::WriteResult write_single_coil(uint16_t, bool, rodbus::Database &) override { throw std::runtime_error("on purpose"); }
    rodbus::WriteResult write_single_register(uint16_t, uint16_t, rodbus::Database &) override { throw 42; }
    rodbus::WriteResult write_multiple_coils(uint16_t, rodbus::BitValueIterator &, rodbus::Database &) override { throw 42; }
    rodbus::WriteResult write_multiple_registers(uint16_t, rodbus::RegisterValueIterator &, rodbus::Database &) override { throw 42; }
};

class WriteCallback : public rodbus::WriteCallback {
public:
    explicit WriteCallback(std::promise<rodbus::RequestError> &result) : result(result) {}

private:
    std::promise<rodbus::RequestError> &result;

    void on_complete(rodbus::Nothing) override { result.set_value(rodbus::RequestError::ok); }
    void on_failure(rodbus::RequestError error) override { result.set_value(error); }
};

void run()
{
    // the callbacks refer to these, so they outlive the runtime
    std::promise<bool> connected;
    std::promise<bool> disconnected;
    std::promise<rodbus::RequestError> coil_written;
    std::promise<rodbus::RequestError> register_written;
    int changes = 0;

    rodbus::RuntimeConfig config;
    config.num_core_threads = 2;
    rodbus::Runtime runtime(config);

    rodbus::DeviceMap map;
    map.add_device(1, std::make_unique<ThrowingHandler>());
    rodbus::TcpServerConfig server_config("127.0.0.1", 0);
    auto server = rodbus::Server::start_tcp(runtime, server_config, map);

    rodbus::TcpClientConfig client_config("127.0.0.1", server.get_local_port());
    bool refused = false;
    try {
        rodbus::Client::create_tcp(runtime, client_config, nullptr);
    }
    catch (const std::invalid_argument &) {
        refused = true;
    }
    check(refused, "a null listener is refused");

    auto listener = rodbus::functional::client_state_listener([&](rodbus::ClientState state) {
        if (changes == 0 && state == rodbus::ClientState::connected) {
            changes = 1;
            connected.set_value(true);
        }
        else if (changes == 1 && state != rodbus::ClientState::connected) {
            changes = 2;
            disconnected.set_value(true);
        }
    });
    auto client = rodbus::Client::create_tcp(runtime, client_config, std::move(listener));
    client.enable();
    auto is_connected = connected.get_future();
    wait_for(is_connected, "connect");

    const rodbus::RequestParam param(1, std::chrono::seconds(5));
    // one throws an exception, the other a value of another type
    client.write_single_coil(param, rodbus::BitValue(0, true), std::make_unique<WriteCallback>(coil_written));
    auto coil = coil_written.get_future();
    check(wait_for(coil, "answer the coil") == rodbus::RequestError::modbus_exception_server_device_failure, "a handler that throws fails the write");
    client.write_single_register(param, rodbus::RegisterValue(0, 1), std::make_unique<WriteCallback>(register_written));
    auto reg = register_written.get_future();
    check(wait_for(reg, "answer the register") == rodbus::RequestError::modbus_exception_server_device_failure, "a handler that throws an int fails the write");

    server.shutdown();
    auto is_disconnected = disconnected.get_future();
    wait_for(is_disconnected, "close the connection of a server that shut down");

    client.shutdown();
    client.shutdown();
    std::promise<rodbus::RequestError> unused;
    try {
        client.write_single_coil(param, rodbus::BitValue(0, true), std::make_unique<WriteCallback>(unused));
        check(false, "a request after a shutdown is refused");
    }
    catch (const rodbus::ParamException &ex) {
        check(ex.error == rodbus::ParamError::shutdown, std::string("refused for the shutdown, not: ") + ex.what());
    }
}

void check_ok(rodbus_param_error_t error, const std::string &what)
{
    check(error == RODBUS_PARAM_ERROR_OK, what + ": " + rodbus_param_error_to_string(error));
}

using Result = std::promise<rodbus_request_error_t>;

template <class T> void on_complete(T, void *ctx) { static_cast<Result *>(ctx)->set_value(RODBUS_REQUEST_ERROR_OK); }
void on_failure(rodbus_request_error_t error, void *ctx) { static_cast<Result *>(ctx)->set_value(error); }

// only the C interface can leave a callback null, so this uses it
void run_without_callbacks()
{
    // the callbacks refer to these, so they outlive the runtime
    std::promise<void> connected;
    Result read;
    Result written;

    rodbus_runtime_config_t runtime_config = rodbus_runtime_config_init();
    runtime_config.num_core_threads = 2;
    rodbus_runtime_t *runtime = nullptr;
    check_ok(rodbus_runtime_create(runtime_config, &runtime), "create a runtime");
    const auto v12 = RODBUS_MIN_TLS_VERSION_V12;

    rodbus_device_map_t *map = rodbus_device_map_create();
    rodbus_device_t *device = nullptr;
    check_ok(rodbus_device_map_add_device(map, 1, rodbus_write_handler_t{}, &device), "add a device");
    rodbus_database_transaction_t add_coil{};
    add_coil.execute = [](rodbus_database_t *database, void *) { rodbus_database_add_coil(database, 0, false); };
    check_ok(rodbus_device_transaction(device, add_coil), "add a coil");
    rodbus_tcp_server_config_t *server_config = nullptr;
    check_ok(rodbus_tcp_server_config_create("127.0.0.1", 0, &server_config), "create a server's configuration");
    rodbus_tls_server_config_t *server_tls = nullptr;
    check_ok(rodbus_tls_server_config_trust_ca(CERTS "ca_cert.pem", rodbus_tls_identity_files_init(CERTS "server_cert.pem", CERTS "server_key.pem"), v12, &server_tls),
             "load the server's certificate");
    // lets the write through to the write handler, which has no callback for it either
    rodbus_authorization_handler_t handler{};
    handler.write_single_coil = [](uint8_t, uint16_t, const char *, void *) { return RODBUS_AUTHORIZATION_ALLOW; };
    rodbus_server_t *server = nullptr;
    check_ok(rodbus_server_start_tls_with_authorization(runtime, server_config, server_tls, map, handler, &server), "start a server");

    rodbus_tcp_client_config_t *client_config = nullptr;
    check_ok(rodbus_tcp_client_config_create("127.0.0.1", rodbus_server_get_local_port(server), &client_config), "create a client's configuration");
    rodbus_tls_client_config_t *client_tls = nullptr;
    check_ok(rodbus_tls_client_config_trust_ca("test.com", CERTS "ca_cert.pem", rodbus_tls_identity_files_init(CERTS "client_cert.pem", CERTS "client_key.pem"), v12,
                                               &client_tls),
             "load the client's certificate");
    rodbus_client_state_listener_t listener{};
    listener.on_change = [](rodbus_client_state_t state, void *ctx) {
        if (state == RODBUS_CLIENT_STATE_CONNECTED) {
            static_cast<std::promise<void> *>(ctx)->set_value();
        }
    };
    listener.ctx = &connected;
    rodbus_client_t *client = nullptr;
    check_ok(rodbus_client_create_tls(runtime, client_config, client_tls, listener, &client), "create a client");
    rodbus_client_enable(client);
    auto is_connected = connected.get_future();
    wait_for(is_connected, "connect");

    const auto param = rodbus_request_param_init(1, 5000);
    check_ok(rodbus_client_read_coils(client, param, rodbus_address_range_init(0, 1),
                                      rodbus_bit_read_callback_t{on_complete<rodbus_bit_value_iterator_t *>, on_failure, nullptr, &read}),
             "read a coil");
    auto read_result = read.get_future();
    check(wait_for(read_result, "answer the read") == RODBUS_REQUEST_ERROR_MODBUS_EXCEPTION_ILLEGAL_FUNCTION, "a null authorization callback denies");
    check_ok(rodbus_client_write_single_coil(client, param, rodbus_bit_value_init(0, true),
                                             rodbus_write_callback_t{on_complete<rodbus_nothing_t>, on_failure, nullptr, &written}),
             "write a coil");
    auto write_result = written.get_future();
    check(wait_for(write_result, "answer the write") == RODBUS_REQUEST_ERROR_MODBUS_EXCEPTION_ILLEGAL_FUNCTION, "a null write callback refuses the write");

    rodbus_client_destroy(client);
    rodbus_tls_client_config_destroy(client_tls);
    rodbus_tcp_client_config_destroy(client_config);
    rodbus_server_destroy(server);
    rodbus_tls_server_config_destroy(server_tls);
    rodbus_tcp_server_config_destroy(server_config);
    rodbus_device_destroy(device);
    rodbus_device_map_destroy(map);
    rodbus_runtime_destroy(runtime);
}

} // namespace

int main()
{
    try {
        run();
        run_without_callbacks();
    }
    catch (const std::exception &ex) {
        std::cout << "lifecycle test failed: " << ex.what() << std::endl;
        return 1;
    }
    std::cout << "lifecycle test passed" << std::endl;
    return 0;
}
