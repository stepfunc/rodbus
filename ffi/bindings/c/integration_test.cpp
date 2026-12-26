// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

// A client reads from and writes to a server: each kind of request carries its indexes and values both
// ways. Run by ctest. Each wait is bounded.

#include "rodbus.hpp"

#include <chrono>
#include <future>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>
#include <utility>
#include <vector>

namespace {

constexpr uint8_t unit_id = 7;
// a request fails with a timeout before the test stops waiting for it
const auto request_timeout = std::chrono::seconds(20);
const auto wait_timeout = std::chrono::seconds(30);

// every table has the points 300 to 306, with values of its own, so a lost start index, swapped
// values and the wrong table all show
constexpr uint16_t first_point = 300;
const std::vector<bool> coils{false, true, true, false, false, false, true};
const std::vector<bool> discrete_inputs{true, false, false, true, false, false, false};
const std::vector<uint16_t> holding_registers{7, 1, 0x0203, 0xFFFF, 0, 0, 0};
const std::vector<uint16_t> input_registers{8, 0xCAFE, 0, 2, 0, 0, 0};

void check(bool condition, const std::string &what)
{
    if (!condition) {
        throw std::runtime_error("check failed: " + what);
    }
}

void check_text(const std::string &expected, const std::string &actual, const std::string &what)
{
    check(expected == actual, what + ": expected \"" + expected + "\", got \"" + actual + "\"");
}

template <class T> T wait_for(std::future<T> future, const std::string &what)
{
    check(future.wait_for(wait_timeout) == std::future_status::ready, what + " in time");
    return future.get();
}

template <class Iterator> std::string to_text(Iterator &it)
{
    std::string text;
    while (it.next()) {
        const auto point = it.get();
        text += " " + std::to_string(point.index) + "=" + std::to_string(point.value);
    }
    return text;
}

struct Answer {
    rodbus::RequestError error;
    std::string values;
};

// Each callback owns its promise: the runtime may still be using it when the test has the answer
template <class Interface, class Iterator> class ReadCallback final : public Interface {
public:
    std::promise<Answer> answer;

private:
    void on_complete(Iterator &it) override { answer.set_value({rodbus::RequestError::ok, to_text(it)}); }
    void on_failure(rodbus::RequestError error) override { answer.set_value({error, ""}); }
};

using ReadBits = ReadCallback<rodbus::BitReadCallback, rodbus::BitValueIterator>;
using ReadRegisters = ReadCallback<rodbus::RegisterReadCallback, rodbus::RegisterValueIterator>;

class WriteCallback final : public rodbus::WriteCallback {
public:
    std::promise<Answer> answer;

private:
    void on_complete(rodbus::Nothing) override { answer.set_value({rodbus::RequestError::ok, ""}); }
    void on_failure(rodbus::RequestError error) override { answer.set_value({error, ""}); }
};

class ConnectedListener final : public rodbus::ClientStateListener {
public:
    std::promise<bool> connected;

private:
    bool reported = false;

    void on_change(rodbus::ClientState state) override
    {
        if (state == rodbus::ClientState::connected && !reported) {
            reported = true;
            connected.set_value(true);
        }
    }
};

// keeps what each write received, and has the server store it
class WriteHandler final : public rodbus::WriteHandler {
public:
    explicit WriteHandler(std::string &received) : received(received) {}

private:
    std::string &received;

    rodbus::WriteResult store(const std::string &write)
    {
        received += write + "\n";
        return rodbus::WriteResult::store();
    }

    rodbus::WriteResult write_single_coil(uint16_t index, bool value, rodbus::Database &) override
    {
        return store("coil " + std::to_string(index) + "=" + std::to_string(value));
    }
    rodbus::WriteResult write_single_register(uint16_t index, uint16_t value, rodbus::Database &) override
    {
        return store("register " + std::to_string(index) + "=" + std::to_string(value));
    }
    rodbus::WriteResult write_multiple_coils(uint16_t start, rodbus::BitValueIterator &it, rodbus::Database &) override
    {
        return store("coils from " + std::to_string(start) + ":" + to_text(it));
    }
    rodbus::WriteResult write_multiple_registers(uint16_t start, rodbus::RegisterValueIterator &it, rodbus::Database &) override
    {
        return store("registers from " + std::to_string(start) + ":" + to_text(it));
    }
};

// `send` makes the request with the callback it's given
template <class Callback, class Send> void check_request(const std::string &what, rodbus::RequestError error, const std::string &values, Send send)
{
    auto callback = std::make_unique<Callback>();
    auto future = callback->answer.get_future();
    send(std::move(callback));
    const auto answer = wait_for(std::move(future), what);
    check(answer.error == error, what + ": expected " + rodbus::to_string(error) + ", got " + rodbus::to_string(answer.error));
    check_text(values, answer.values, what);
}

void add_points(rodbus::Database &database)
{
    for (uint16_t i = 0; i < coils.size(); ++i) {
        const auto index = static_cast<uint16_t>(first_point + i);
        check(database.add_coil(index, coils[i]), "add a coil");
        check(database.add_discrete_input(index, discrete_inputs[i]), "add a discrete input");
        check(database.add_holding_register(index, holding_registers[i]), "add a holding register");
        check(database.add_input_register(index, input_registers[i]), "add an input register");
    }
}

// the values of all the points, one line for each table
std::string read_points(rodbus::Database &database)
{
    std::string bits[2] = {"coils", "discrete inputs"};
    std::string registers[2] = {"holding registers", "input registers"};
    for (uint16_t i = 0; i < coils.size(); ++i) {
        const auto index = static_cast<uint16_t>(first_point + i);
        bits[0] += " " + std::to_string(database.get_coil(index));
        bits[1] += " " + std::to_string(database.get_discrete_input(index));
        registers[0] += " " + std::to_string(database.get_holding_register(index));
        registers[1] += " " + std::to_string(database.get_input_register(index));
    }
    return bits[0] + "\n" + bits[1] + "\n" + registers[0] + "\n" + registers[1];
}

void test_reads(rodbus::Client &client)
{
    const auto ok = rodbus::RequestError::ok;
    const auto illegal_address = rodbus::RequestError::modbus_exception_illegal_data_address;
    const rodbus::RequestParam param(unit_id, request_timeout);
    const rodbus::AddressRange range(301, 3);
    // the last point, and one that doesn't exist
    const rodbus::AddressRange past_end(306, 2);

    check_request<ReadBits>("read coils", ok, " 301=1 302=1 303=0",
                            [&](std::unique_ptr<ReadBits> callback) { client.read_coils(param, range, std::move(callback)); });
    check_request<ReadBits>("read discrete inputs", ok, " 301=0 302=0 303=1",
                            [&](std::unique_ptr<ReadBits> callback) { client.read_discrete_inputs(param, range, std::move(callback)); });
    check_request<ReadRegisters>("read holding registers", ok, " 301=1 302=515 303=65535",
                                 [&](std::unique_ptr<ReadRegisters> callback) { client.read_holding_registers(param, range, std::move(callback)); });
    check_request<ReadRegisters>("read input registers", ok, " 301=51966 302=0 303=2",
                                 [&](std::unique_ptr<ReadRegisters> callback) { client.read_input_registers(param, range, std::move(callback)); });

    check_request<ReadBits>("read a missing coil", illegal_address, "",
                            [&](std::unique_ptr<ReadBits> callback) { client.read_coils(param, past_end, std::move(callback)); });
    check_request<ReadRegisters>("read a missing register", illegal_address, "",
                                 [&](std::unique_ptr<ReadRegisters> callback) { client.read_holding_registers(param, past_end, std::move(callback)); });
}

// each write changes every point it names
void test_writes(rodbus::Client &client)
{
    const auto ok = rodbus::RequestError::ok;
    const rodbus::RequestParam param(unit_id, request_timeout);

    check_request<WriteCallback>("write a coil", ok, "", [&](std::unique_ptr<WriteCallback> callback) {
        client.write_single_coil(param, rodbus::BitValue(303, true), std::move(callback));
    });
    check_request<WriteCallback>("write a register", ok, "", [&](std::unique_ptr<WriteCallback> callback) {
        client.write_single_register(param, rodbus::RegisterValue(302, 0xBEEF), std::move(callback));
    });
    check_request<WriteCallback>("write coils", ok, "", [&](std::unique_ptr<WriteCallback> callback) {
        client.write_multiple_coils(param, 304, std::vector<bool>{true, true, false}, std::move(callback));
    });
    check_request<WriteCallback>("write registers", ok, "", [&](std::unique_ptr<WriteCallback> callback) {
        client.write_multiple_registers(param, 304, std::vector<uint16_t>{0xCAFE, 21, 0xFFFF}, std::move(callback));
    });
}

void run()
{
    // The write handler refers to it, so it outlives the runtime. The device's lock guards it: the
    // handler runs with the device locked.
    std::string received;

    rodbus::RuntimeConfig config;
    config.num_core_threads = 2;
    rodbus::Runtime runtime(config);

    rodbus::DeviceMap map;
    auto device = map.add_device(unit_id, std::make_unique<WriteHandler>(received));
    auto add = rodbus::functional::database_transaction(&add_points);
    device.transaction(add);
    rodbus::TcpServerConfig server_config("127.0.0.1", 0);
    auto server = rodbus::Server::start_tcp(runtime, server_config, map);

    auto listener = std::make_unique<ConnectedListener>();
    auto connected = listener->connected.get_future();
    rodbus::TcpClientConfig client_config("127.0.0.1", server.get_local_port());
    auto client = rodbus::Client::create_tcp(runtime, client_config, std::move(listener));
    client.enable();
    wait_for(std::move(connected), "connect");

    test_reads(client);
    test_writes(client);

    std::string points;
    auto read = rodbus::functional::database_transaction([&](rodbus::Database &database) { points = read_points(database); });
    device.transaction(read);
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
}

} // namespace

int main()
{
    try {
        run();
    }
    catch (const std::exception &ex) {
        std::cout << "integration test failed: " << ex.what() << std::endl;
        return 1;
    }
    std::cout << "integration test passed" << std::endl;
    return 0;
}
