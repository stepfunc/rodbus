// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// A callback that throws answers for itself instead of ending the process, a null interface is refused,
// and a client can be used after its shutdown. Run by ctest. Each wait is bounded.

#include "rodbus.hpp"

#include <chrono>
#include <future>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>

namespace {

const uint16_t port = 50011;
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
    explicit WriteCallback(std::promise<std::string> &result) : result(result) {}

private:
    std::promise<std::string> &result;

    void on_complete(rodbus::Nothing) override { result.set_value("ok"); }
    void on_failure(rodbus::RequestError error) override { result.set_value(rodbus::to_string(error)); }
};

void run()
{
    // the callbacks refer to these, so they outlive the runtime
    std::promise<void> connected;
    std::promise<std::string> written;
    bool reported = false;

    rodbus::RuntimeConfig config;
    config.num_core_threads = 2;
    rodbus::Runtime runtime(config);

    rodbus::DeviceMap map;
    auto configure = rodbus::functional::database_callback([](rodbus::Database &) {});
    map.add_endpoint(1, std::make_unique<ThrowingHandler>(), configure);
    auto filter = rodbus::AddressFilter::any();
    auto server = rodbus::Server::create_tcp(runtime, "127.0.0.1", port, filter, 1, map, rodbus::DecodeLevel::nothing());

    bool refused = false;
    try {
        rodbus::ClientChannel::create_tcp(runtime, "127.0.0.1", port, 1, rodbus::RetryStrategy(), rodbus::DecodeLevel::nothing(), nullptr);
    }
    catch (const std::invalid_argument &) {
        refused = true;
    }
    check(refused, "a null listener is refused");

    auto listener = rodbus::functional::client_state_listener([&](rodbus::ClientState state) {
        if (state == rodbus::ClientState::connected && !reported) {
            reported = true;
            connected.set_value();
        }
    });
    auto client = rodbus::ClientChannel::create_tcp(runtime, "127.0.0.1", port, 1, rodbus::RetryStrategy(), rodbus::DecodeLevel::nothing(), std::move(listener));
    client.enable();
    auto is_connected = connected.get_future();
    wait_for(is_connected, "connect");

    const rodbus::RequestParam param(1, std::chrono::seconds(5));
    client.write_single_coil(param, rodbus::BitValue(0, true), std::make_unique<WriteCallback>(written));
    auto outcome = written.get_future();
    const auto result = wait_for(outcome, "answer the write");
    check(result == rodbus::to_string(rodbus::RequestError::modbus_exception_server_device_failure), "a handler that throws fails the write, not: " + result);

    client.shutdown();
    client.shutdown();
    server.shutdown();
    std::promise<std::string> unused;
    try {
        client.write_single_coil(param, rodbus::BitValue(0, true), std::make_unique<WriteCallback>(unused));
        check(false, "a request after a shutdown is refused");
    }
    catch (const rodbus::ParamException &ex) {
        check(ex.error == rodbus::ParamError::shutdown, std::string("refused for the shutdown, not: ") + ex.what());
    }
}

} // namespace

int main()
{
    try {
        run();
    }
    catch (const std::exception &ex) {
        std::cout << "lifecycle test failed: " << ex.what() << std::endl;
        return 1;
    }
    std::cout << "lifecycle test passed" << std::endl;
    return 0;
}
