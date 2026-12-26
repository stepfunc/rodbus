// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

package io.stepfunc.rodbus.examples;

import static org.joou.Unsigned.*;

import io.stepfunc.rodbus.*;
import io.stepfunc.rodbus.Runtime;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.time.Duration;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;

import org.joou.UShort;

/**
 * Client example for the Rodbus library
 *
 * <p>usage: client &lt;tcp|rtu|tls-ca|tls-self-signed&gt; [endpoint|serial-port]
 *
 * <p>Run it from the repository root so the TLS certificate paths resolve.
 */
public class ClientExample {
    private static final String USAGE = "usage: client <tcp|rtu|tls-ca|tls-self-signed> [endpoint|serial-port]";
    private static final List<String> TRANSPORTS = Arrays.asList("tcp", "rtu", "tls-ca", "tls-self-signed");
    private static final int UNIT_ID = 1;
    private static final String TCP_ENDPOINT = "127.0.0.1:502";
    private static final String TLS_ENDPOINT = "127.0.0.1:802";
    private static final String SERIAL_PORT = "/dev/ttySIM0";
    private static final int MAX_QUEUED_REQUESTS = 10;
    private static final Duration REQUEST_TIMEOUT = Duration.ofSeconds(1);

    public static void main(String[] args) {
        // ANCHOR: logging_init
        // initialize logging with the default configuration
        Logging.configure(new LoggingConfig(), new ConsoleLogger());
        // ANCHOR_END: logging_init

        if (args.length < 1 || args.length > 2 || !TRANSPORTS.contains(args[0])) {
            usage();
        }
        final String transport = args[0];
        final String argument = args.length == 2 ? args[1] : null;

        // ANCHOR: runtime_init
        RuntimeConfig runtimeConfig = new RuntimeConfig().withNumCoreThreads(ushort(4));
        Runtime runtime = new Runtime(runtimeConfig);
        // ANCHOR_END: runtime_init

        Client client = null;
        try {
            client = createClient(runtime, transport, argument);
            client.enable();

            // ANCHOR: request_param
            final RequestParam param = new RequestParam(ubyte(UNIT_ID), REQUEST_TIMEOUT);
            // ANCHOR_END: request_param
            // ANCHOR: address_range
            final AddressRange range = new AddressRange(ushort(0), ushort(5));
            // ANCHOR_END: address_range

            printHelp();

            // exit on "x" or at the end of input
            final BufferedReader reader = new BufferedReader(new InputStreamReader(System.in));
            while (true) {
                final String line = reader.readLine();
                if (line == null || line.equals("x")) {
                    return;
                } else if (line.equals("help")) {
                    printHelp();
                } else {
                    runCommand(client, param, range, line);
                }
            }
        } catch (Exception ex) {
            System.err.println("error: " + ex.getMessage());
        } finally {
            if (client != null) {
                client.shutdown();
            }
            // ANCHOR: runtime_shutdown
            runtime.shutdown();
            // ANCHOR_END: runtime_shutdown
        }

        // only reached after an error, since the command loop exits by returning
        System.exit(1);
    }

    private static Client createClient(Runtime runtime, String transport, String argument) {
        if (transport.equals("tcp")) {
            final String endpoint = argument != null ? argument : TCP_ENDPOINT;
            return createTcpClient(runtime, getHost(endpoint), getPort(endpoint));
        } else if (transport.equals("rtu")) {
            return createRtuClient(runtime, argument != null ? argument : SERIAL_PORT);
        } else if (transport.equals("tls-ca")) {
            final String endpoint = argument != null ? argument : TLS_ENDPOINT;
            return createTlsClient(runtime, getHost(endpoint), getPort(endpoint), getCaTlsConfig());
        } else {
            // tls-self-signed, the only transport left after the check in main
            final String endpoint = argument != null ? argument : TLS_ENDPOINT;
            return createTlsClient(runtime, getHost(endpoint), getPort(endpoint), getSelfSignedTlsConfig());
        }
    }

    private static Client createTcpClient(Runtime runtime, String host, UShort port) {
        // ANCHOR: create_tcp_client
        TcpClientConfig config = new TcpClientConfig(host, port);
        config.setMaxQueuedRequests(ushort(MAX_QUEUED_REQUESTS));
        config.setDecodeLevel(new DecodeLevel(AppDecodeLevel.HEADER, FrameDecodeLevel.NOTHING, PhysDecodeLevel.NOTHING));

        Client client = Client.createTcp(runtime, config, new PrintingClientStateListener());
        // ANCHOR_END: create_tcp_client

        return client;
    }

    private static Client createRtuClient(Runtime runtime, String path) {
        // ANCHOR: create_rtu_client
        RtuClientConfig config = new RtuClientConfig(path, new SerialPortSettings());
        config.setMaxQueuedRequests(ushort(MAX_QUEUED_REQUESTS));
        config.setDecodeLevel(new DecodeLevel(AppDecodeLevel.HEADER, FrameDecodeLevel.NOTHING, PhysDecodeLevel.NOTHING));

        Client client = Client.createRtu(runtime, config, new PrintingPortStateListener());
        // ANCHOR_END: create_rtu_client

        return client;
    }

    private static Client createTlsClient(Runtime runtime, String host, UShort port, TlsClientConfig tlsConfig) {
        // ANCHOR: create_tls_client
        TcpClientConfig config = new TcpClientConfig(host, port);
        config.setMaxQueuedRequests(ushort(MAX_QUEUED_REQUESTS));
        config.setDecodeLevel(new DecodeLevel(AppDecodeLevel.HEADER, FrameDecodeLevel.NOTHING, PhysDecodeLevel.NOTHING));

        Client client = Client.createTls(runtime, config, tlsConfig, new PrintingClientStateListener());
        // ANCHOR_END: create_tls_client

        return client;
    }

    private static TlsClientConfig getCaTlsConfig() {
        // ANCHOR: tls_ca_chain_config
        TlsClientConfig tlsConfig = TlsClientConfig.trustCa(
                "test.com", // name expected in the server certificate
                "./certs/ca_chain/ca_cert.pem",
                new TlsIdentityFiles("./certs/ca_chain/client_cert.pem", "./certs/ca_chain/client_key.pem"),
                MinTlsVersion.V12
        );
        // ANCHOR_END: tls_ca_chain_config

        return tlsConfig;
    }

    private static TlsClientConfig getSelfSignedTlsConfig() {
        // ANCHOR: tls_self_signed_config
        TlsClientConfig tlsConfig = TlsClientConfig.pinCertificate(
                "./certs/self_signed/entity2_cert.pem", // server certificate
                new TlsIdentityFiles("./certs/self_signed/entity1_cert.pem", "./certs/self_signed/entity1_key.pem"),
                MinTlsVersion.V12
        );
        // ANCHOR_END: tls_self_signed_config

        return tlsConfig;
    }

    private static void printHelp() {
        System.out.println("Commands:");
        System.out.println("  help - print this list");
        System.out.println("  x - exit");
        System.out.println("  ec - enable the client");
        System.out.println("  dc - disable the client");
        System.out.println("  ed - enable protocol decoding");
        System.out.println("  dd - disable protocol decoding");
        System.out.println("  rc - read coils 0 to 4");
        System.out.println("  rdi - read discrete inputs 0 to 4");
        System.out.println("  rhr - read holding registers 0 to 4");
        System.out.println("  rir - read input registers 0 to 4");
        System.out.println("  wsc - write coil 0 = true");
        System.out.println("  wsr - write holding register 0 = 76");
        System.out.println("  wmc - write coils 0 and 1 = true, false");
        System.out.println("  wmr - write holding registers 0 and 1 = 0xCA, 0xFE");
    }

    private static void runCommand(Client client, RequestParam param, AddressRange range, String cmd) {
        try {
            // the settings commands only queue the change; the listener shows the client's state
            if (cmd.equals("ec")) {
                client.enable();
                System.out.println(cmd + ": requested");
            } else if (cmd.equals("dc")) {
                client.disable();
                System.out.println(cmd + ": requested");
            } else if (cmd.equals("ed")) {
                client.setDecodeLevel(new DecodeLevel(AppDecodeLevel.VALUES, FrameDecodeLevel.HEADER, PhysDecodeLevel.LENGTH));
                System.out.println(cmd + ": requested");
            } else if (cmd.equals("dd")) {
                client.setDecodeLevel(DecodeLevel.nothing());
                System.out.println(cmd + ": requested");
            } else if (cmd.equals("rc")) {
                // ANCHOR: read_coils
                handleBitResult(cmd, "coil", client.readCoils(param, range));
                // ANCHOR_END: read_coils
            } else if (cmd.equals("rdi")) {
                handleBitResult(cmd, "discrete input", client.readDiscreteInputs(param, range));
            } else if (cmd.equals("rhr")) {
                handleRegisterResult(cmd, "holding register", client.readHoldingRegisters(param, range));
            } else if (cmd.equals("rir")) {
                handleRegisterResult(cmd, "input register", client.readInputRegisters(param, range));
            } else if (cmd.equals("wsc")) {
                // ANCHOR: write_single_coil
                handleWriteResult(cmd, client.writeSingleCoil(param, new BitValue(ushort(0), true)));
                // ANCHOR_END: write_single_coil
            } else if (cmd.equals("wsr")) {
                handleWriteResult(cmd, client.writeSingleRegister(param, new RegisterValue(ushort(0), ushort(76))));
            } else if (cmd.equals("wmc")) {
                handleWriteResult(cmd, client.writeMultipleCoils(param, ushort(0), Arrays.asList(true, false)));
            } else if (cmd.equals("wmr")) {
                // ANCHOR: write_multiple_registers
                handleWriteResult(cmd, client.writeMultipleRegisters(param, ushort(0), Arrays.asList(ushort(0xCA), ushort(0xFE))));
                // ANCHOR_END: write_multiple_registers
            } else {
                System.out.println(cmd + ": unknown command, type help for a list");
            }
        } catch (ParamException ex) {
            System.out.println(cmd + ": " + ex.getMessage());
        }
    }

    // ANCHOR: handle_bit_result
    // waits for the result and prints it
    private static void handleBitResult(String cmd, String name, CompletableFuture<List<BitValue>> result) {
        try {
            final List<BitValue> values = result.join();
            System.out.println(cmd + ": success");
            for (BitValue value : values) {
                System.out.println(name + " " + value.index.intValue() + ": " + value.value);
            }
        } catch (CompletionException ex) {
            System.out.println(cmd + ": " + ex.getCause().getMessage());
        }
    }
    // ANCHOR_END: handle_bit_result

    private static void handleRegisterResult(String cmd, String name, CompletableFuture<List<RegisterValue>> result) {
        try {
            final List<RegisterValue> values = result.join();
            System.out.println(cmd + ": success");
            for (RegisterValue value : values) {
                System.out.println(name + " " + value.index.intValue() + ": " + value.value.intValue());
            }
        } catch (CompletionException ex) {
            System.out.println(cmd + ": " + ex.getCause().getMessage());
        }
    }

    // ANCHOR: handle_write_result
    // waits for the result and prints it
    private static void handleWriteResult(String cmd, CompletableFuture<Nothing> result) {
        try {
            result.join();
            System.out.println(cmd + ": success");
        } catch (CompletionException ex) {
            System.out.println(cmd + ": " + ex.getCause().getMessage());
        }
    }
    // ANCHOR_END: handle_write_result

    // ANCHOR: logging_interface
    private static class ConsoleLogger implements Logger {
        @Override
        public void onMessage(LogLevel level, String message) {
            // the message already carries the level and ends in a newline
            System.out.print(message);
        }
    }
    // ANCHOR_END: logging_interface

    private static class PrintingClientStateListener implements ClientStateListener {
        @Override
        public void onChange(ClientState state) {
            System.out.println("client state: " + getDescription(state));
        }

        private static String getDescription(ClientState state) {
            if (state == ClientState.DISABLED) {
                return "disabled";
            } else if (state == ClientState.CONNECTING) {
                return "connecting";
            } else if (state == ClientState.CONNECTED) {
                return "connected";
            } else if (state == ClientState.WAIT_AFTER_FAILED_CONNECT) {
                return "connect failed, waiting to retry";
            } else if (state == ClientState.WAIT_AFTER_DISCONNECT) {
                return "disconnected, waiting to reconnect";
            } else {
                return "shutdown";
            }
        }
    }

    private static class PrintingPortStateListener implements PortStateListener {
        @Override
        public void onChange(PortState state) {
            System.out.println("port state: " + getDescription(state));
        }

        private static String getDescription(PortState state) {
            if (state == PortState.DISABLED) {
                return "disabled";
            } else if (state == PortState.WAIT) {
                return "open failed, waiting to retry";
            } else if (state == PortState.OPEN) {
                return "open";
            } else {
                return "shutdown";
            }
        }
    }

    private static String getHost(String endpoint) {
        return endpoint.substring(0, getPortSeparator(endpoint));
    }

    private static UShort getPort(String endpoint) {
        return ushort(Integer.parseInt(endpoint.substring(getPortSeparator(endpoint) + 1)));
    }

    // the bindings take the host and the port separately: split "host:port" at the last ':'
    private static int getPortSeparator(String endpoint) {
        final int separator = endpoint.lastIndexOf(':');
        if (separator < 0) {
            throw new IllegalArgumentException("endpoint is not host:port: " + endpoint);
        }
        return separator;
    }

    private static void usage() {
        System.err.println(USAGE);
        System.exit(-1);
    }
}
