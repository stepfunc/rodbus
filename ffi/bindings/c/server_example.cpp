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

#include "rodbus.hpp"

#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>

constexpr const char *USAGE = "usage: server <tcp|rtu|tls-ca|tls-self-signed> [endpoint|serial-port]";
constexpr uint8_t UNIT_ID = 1;
constexpr const char *TCP_ENDPOINT = "127.0.0.1:502";
constexpr const char *TLS_ENDPOINT = "127.0.0.1:802";
constexpr const char *SERIAL_PORT = "/dev/ttySIM1";
constexpr uint16_t MAX_SESSIONS = 10;
constexpr uint16_t POINT_COUNT = 10;

// host and port of an endpoint, which the bindings take separately
struct Endpoint {
    std::string host;
    uint16_t port;
};

rodbus::Device add_device(rodbus::DeviceMap &map);
rodbus::Server start_server(rodbus::Runtime &runtime, const std::string &transport, const std::string &argument, rodbus::DeviceMap &map);
rodbus::Server start_tcp_server(rodbus::Runtime &runtime, const Endpoint &endpoint, rodbus::DeviceMap &map);
rodbus::Server start_rtu_server(rodbus::Runtime &runtime, const std::string &path, rodbus::DeviceMap &map);
rodbus::Server start_tls_server(rodbus::Runtime &runtime, const Endpoint &endpoint, rodbus::TlsServerConfig tls_config, rodbus::DeviceMap &map);
rodbus::TlsServerConfig get_ca_chain_config();
rodbus::TlsServerConfig get_self_signed_config();
void run_server(rodbus::Server &server, rodbus::Device &device);
void print_help();
void run_command(rodbus::Server &server, rodbus::Device &device, const std::string &cmd);
std::unique_ptr<rodbus::Logger> create_logger();
std::unique_ptr<rodbus::WriteHandler> create_write_handler();
std::unique_ptr<rodbus::AuthorizationHandler> create_auth_handler();
Endpoint split_endpoint(const std::string &endpoint);
const char *default_argument(const std::string &transport);
void print_usage();

int main(int argc, char *argv[])
{
    // the transport, then optionally the endpoint or serial port
    const char *default_arg = (argc == 2 || argc == 3) ? default_argument(argv[1]) : nullptr;
    if (!default_arg) {
        print_usage();
        return EXIT_FAILURE;
    }
    const std::string transport = argv[1];
    const std::string argument = (argc == 3) ? argv[2] : default_arg;

    try {
        // initialize logging with the default configuration
        rodbus::Logging::configure(rodbus::LoggingConfig(), create_logger());

        auto runtime_config = rodbus::RuntimeConfig();
        runtime_config.num_core_threads = 4;
        auto runtime = rodbus::Runtime(runtime_config);

        // destroyed before the runtime, in reverse order of declaration
        // ANCHOR: device_map_create
        auto map = rodbus::DeviceMap();
        // ANCHOR_END: device_map_create
        auto device = add_device(map);
        auto server = start_server(runtime, transport, argument, map);
        run_server(server, device);
        server.shutdown();
    }
    catch (const std::exception &ex) {
        std::cout << std::string("error: ") + ex.what() + "\n";
        return EXIT_FAILURE;
    }

    return EXIT_SUCCESS;
}

rodbus::Device add_device(rodbus::DeviceMap &map)
{
    // ANCHOR: add_device
    auto device = map.add_device(UNIT_ID, create_write_handler());

    // POINT_COUNT points of each type, starting at index 0
    auto add_points = rodbus::functional::database_transaction([](rodbus::Database &db) {
        for (uint16_t i = 0; i < POINT_COUNT; ++i) {
            db.add_coil(i, false);
            db.add_discrete_input(i, false);
            db.add_holding_register(i, 0);
            db.add_input_register(i, 0);
        }
    });
    device.transaction(add_points);
    // ANCHOR_END: add_device

    return device;
}

rodbus::Server start_server(rodbus::Runtime &runtime, const std::string &transport, const std::string &argument, rodbus::DeviceMap &map)
{
    if (transport == "tcp") {
        return start_tcp_server(runtime, split_endpoint(argument), map);
    }
    else if (transport == "rtu") {
        return start_rtu_server(runtime, argument, map);
    }
    else if (transport == "tls-ca") {
        return start_tls_server(runtime, split_endpoint(argument), get_ca_chain_config(), map);
    }
    else {
        // main only accepts known transports, so this is tls-self-signed
        return start_tls_server(runtime, split_endpoint(argument), get_self_signed_config(), map);
    }
}

rodbus::Server start_tcp_server(rodbus::Runtime &runtime, const Endpoint &endpoint, rodbus::DeviceMap &map)
{
    // ANCHOR: start_tcp_server
    auto config = rodbus::TcpServerConfig(endpoint.host, endpoint.port);
    config.set_max_sessions(MAX_SESSIONS);
    config.set_decode_level(rodbus::DecodeLevel(rodbus::AppDecodeLevel::header, rodbus::FrameDecodeLevel::nothing, rodbus::PhysDecodeLevel::nothing));

    auto server = rodbus::Server::start_tcp(runtime, config, map);
    // ANCHOR_END: start_tcp_server

    return server;
}

rodbus::Server start_rtu_server(rodbus::Runtime &runtime, const std::string &path, rodbus::DeviceMap &map)
{
    // ANCHOR: start_rtu_server
    auto config = rodbus::RtuServerConfig(path, rodbus::SerialPortSettings());
    config.set_decode_level(rodbus::DecodeLevel(rodbus::AppDecodeLevel::header, rodbus::FrameDecodeLevel::nothing, rodbus::PhysDecodeLevel::nothing));

    auto server = rodbus::Server::start_rtu(runtime, config, map);
    // ANCHOR_END: start_rtu_server

    return server;
}

rodbus::Server start_tls_server(rodbus::Runtime &runtime, const Endpoint &endpoint, rodbus::TlsServerConfig tls_config, rodbus::DeviceMap &map)
{
    // ANCHOR: start_tls_server
    auto config = rodbus::TcpServerConfig(endpoint.host, endpoint.port);
    config.set_max_sessions(MAX_SESSIONS);
    config.set_decode_level(rodbus::DecodeLevel(rodbus::AppDecodeLevel::header, rodbus::FrameDecodeLevel::nothing, rodbus::PhysDecodeLevel::nothing));

    auto server = rodbus::Server::start_tls_with_authorization(runtime, config, tls_config, map, create_auth_handler());
    // ANCHOR_END: start_tls_server

    return server;
}

rodbus::TlsServerConfig get_ca_chain_config()
{
    // ANCHOR: tls_ca_chain_config
    auto tls_config = rodbus::TlsServerConfig::trust_ca(
        "./certs/ca_chain/ca_cert.pem", // CA certificate
        rodbus::TlsIdentityFiles(
            "./certs/ca_chain/server_cert.pem", // server certificate
            "./certs/ca_chain/server_key.pem"   // server private key
        ),
        rodbus::MinTlsVersion::v12
    );
    // ANCHOR_END: tls_ca_chain_config

    return tls_config;
}

rodbus::TlsServerConfig get_self_signed_config()
{
    // ANCHOR: tls_self_signed_config
    auto tls_config = rodbus::TlsServerConfig::pin_certificate(
        "./certs/self_signed/entity1_cert.pem", // client certificate
        rodbus::TlsIdentityFiles(
            "./certs/self_signed/entity2_cert.pem", // server certificate
            "./certs/self_signed/entity2_key.pem"   // server private key
        ),
        rodbus::MinTlsVersion::v12
    );
    // ANCHOR_END: tls_self_signed_config

    return tls_config;
}

// run the console until "x" or the end of input
void run_server(rodbus::Server &server, rodbus::Device &device)
{
    print_help();

    std::string cmd;
    while (std::getline(std::cin, cmd)) {
        if (!cmd.empty() && cmd.back() == '\r') {
            cmd.pop_back();
        }

        if (cmd == "x") {
            return;
        }
        else if (cmd == "help") {
            print_help();
        }
        else {
            try {
                run_command(server, device, cmd);
            }
            catch (const std::exception &ex) {
                std::cout << cmd + ": " + ex.what() + "\n";
            }
        }
    }
}

void print_help()
{
    // a single write, so a callback's output can't land in the middle of the list
    std::cout << "Commands:\n"
                 "  help - print this list\n"
                 "  x - exit\n"
                 "  ed - enable protocol decoding\n"
                 "  dd - disable protocol decoding\n"
                 "  uc - toggle every coil\n"
                 "  udi - toggle every discrete input\n"
                 "  uhr - increment every holding register\n"
                 "  uir - increment every input register\n";
}

// the update transactions run with the device locked, so client writes in between
// aren't lost; every point below POINT_COUNT exists, so the getters don't throw
void run_command(rodbus::Server &server, rodbus::Device &device, const std::string &cmd)
{
    // the decode level commands only queue the change
    if (cmd == "ed") {
        server.set_decode_level(rodbus::DecodeLevel(rodbus::AppDecodeLevel::values, rodbus::FrameDecodeLevel::header, rodbus::PhysDecodeLevel::length));
        std::cout << cmd + ": requested\n";
    }
    else if (cmd == "dd") {
        server.set_decode_level(rodbus::DecodeLevel::nothing());
        std::cout << cmd + ": requested\n";
    }
    else if (cmd == "uc") {
        // ANCHOR: update_coil
        auto transaction = rodbus::functional::database_transaction([](rodbus::Database &db) {
            for (uint16_t i = 0; i < POINT_COUNT; ++i) {
                db.update_coil(i, !db.get_coil(i));
            }
        });
        device.transaction(transaction);
        // ANCHOR_END: update_coil
        std::cout << cmd + ": success\n";
    }
    else if (cmd == "udi") {
        auto transaction = rodbus::functional::database_transaction([](rodbus::Database &db) {
            for (uint16_t i = 0; i < POINT_COUNT; ++i) {
                db.update_discrete_input(i, !db.get_discrete_input(i));
            }
        });
        device.transaction(transaction);
        std::cout << cmd + ": success\n";
    }
    else if (cmd == "uhr") {
        auto transaction = rodbus::functional::database_transaction([](rodbus::Database &db) {
            for (uint16_t i = 0; i < POINT_COUNT; ++i) {
                db.update_holding_register(i, static_cast<uint16_t>(db.get_holding_register(i) + 1)); // 65535 wraps to 0
            }
        });
        device.transaction(transaction);
        std::cout << cmd + ": success\n";
    }
    else if (cmd == "uir") {
        auto transaction = rodbus::functional::database_transaction([](rodbus::Database &db) {
            for (uint16_t i = 0; i < POINT_COUNT; ++i) {
                db.update_input_register(i, static_cast<uint16_t>(db.get_input_register(i) + 1)); // 65535 wraps to 0
            }
        });
        device.transaction(transaction);
        std::cout << cmd + ": success\n";
    }
    else {
        std::cout << cmd + ": unknown command, type help for a list\n";
    }
}

// receives the log messages: each one already ends in a newline
class Logger : public rodbus::Logger {
    void on_message(rodbus::LogLevel level, const char *message) override
    {
        std::cout << message;
    }
};

std::unique_ptr<rodbus::Logger> create_logger()
{
    return std::make_unique<Logger>();
}

// ANCHOR: write_handler
// each callback prints the values, which the server then stores if all the points exist
class WriteHandler : public rodbus::WriteHandler {
    rodbus::WriteResult write_single_coil(uint16_t index, bool value, rodbus::Database &db) override
    {
        std::cout << "write coil " + std::to_string(index) + ": " + (value ? "true" : "false") + "\n";
        return rodbus::WriteResult::store();
    }

    rodbus::WriteResult write_single_register(uint16_t index, uint16_t value, rodbus::Database &db) override
    {
        std::cout << "write holding register " + std::to_string(index) + ": " + std::to_string(value) + "\n";
        return rodbus::WriteResult::store();
    }

    rodbus::WriteResult write_multiple_coils(uint16_t start, rodbus::BitValueIterator &it, rodbus::Database &db) override
    {
        while (it.next()) {
            const auto value = it.get();
            std::cout << "write coil " + std::to_string(value.index) + ": " + (value.value ? "true" : "false") + "\n";
        }
        return rodbus::WriteResult::store();
    }

    rodbus::WriteResult write_multiple_registers(uint16_t start, rodbus::RegisterValueIterator &it, rodbus::Database &db) override
    {
        while (it.next()) {
            const auto value = it.get();
            std::cout << "write holding register " + std::to_string(value.index) + ": " + std::to_string(value.value) + "\n";
        }
        return rodbus::WriteResult::store();
    }
};

std::unique_ptr<rodbus::WriteHandler> create_write_handler()
{
    return std::make_unique<WriteHandler>();
}
// ANCHOR_END: write_handler

// ANCHOR: auth_handler
// allows any role to read, and only the "operator" role to write
class AuthorizationHandler : public rodbus::AuthorizationHandler {
    rodbus::Authorization read_coils(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return rodbus::Authorization::allow;
    }

    rodbus::Authorization read_discrete_inputs(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return rodbus::Authorization::allow;
    }

    rodbus::Authorization read_holding_registers(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return rodbus::Authorization::allow;
    }

    rodbus::Authorization read_input_registers(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return rodbus::Authorization::allow;
    }

    rodbus::Authorization write_single_coil(uint8_t unit_id, uint16_t index, const char *role) override
    {
        return authorize_write(unit_id, role);
    }

    rodbus::Authorization write_single_register(uint8_t unit_id, uint16_t index, const char *role) override
    {
        return authorize_write(unit_id, role);
    }

    rodbus::Authorization write_multiple_coils(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return authorize_write(unit_id, role);
    }

    rodbus::Authorization write_multiple_registers(uint8_t unit_id, const rodbus::AddressRange &range, const char *role) override
    {
        return authorize_write(unit_id, role);
    }

    static rodbus::Authorization authorize_write(uint8_t unit_id, const char *role)
    {
        if (std::strcmp(role, "operator") == 0) {
            return rodbus::Authorization::allow;
        }
        std::cout << "denied write to unit " + std::to_string(unit_id) + " for role '" + role + "'\n";
        return rodbus::Authorization::deny;
    }
};

std::unique_ptr<rodbus::AuthorizationHandler> create_auth_handler()
{
    return std::make_unique<AuthorizationHandler>();
}
// ANCHOR_END: auth_handler

// split "host:port" at the last ':', since the bindings take the host and port separately
Endpoint split_endpoint(const std::string &endpoint)
{
    const auto colon = endpoint.rfind(':');
    const auto port = (colon == std::string::npos) ? std::string() : endpoint.substr(colon + 1);
    if (port.empty() || port.size() > 5 || port.find_first_not_of("0123456789") != std::string::npos || std::stoul(port) > UINT16_MAX) {
        throw std::invalid_argument("invalid endpoint: " + endpoint);
    }
    return Endpoint{endpoint.substr(0, colon), static_cast<uint16_t>(std::stoul(port))};
}

// the default endpoint or serial port of a transport, or nullptr if the transport is unknown
const char *default_argument(const std::string &transport)
{
    if (transport == "tcp") {
        return TCP_ENDPOINT;
    }
    else if (transport == "rtu") {
        return SERIAL_PORT;
    }
    else if (transport == "tls-ca" || transport == "tls-self-signed") {
        return TLS_ENDPOINT;
    }
    else {
        return nullptr;
    }
}

void print_usage()
{
    std::cerr << std::string(USAGE) + "\n";
}
