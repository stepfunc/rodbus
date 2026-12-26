// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

package io.stepfunc.rodbus.tests;

import io.stepfunc.rodbus.*;
import io.stepfunc.rodbus.Runtime;
import org.joou.UByte;
import org.joou.UShort;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.Timeout;

import java.lang.ref.WeakReference;
import java.nio.file.Files;
import java.nio.file.Path;
import java.time.Duration;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.joou.Unsigned.*;

/** What happens after a shutdown, and when a callback throws */
// in a thread of its own, since an interrupt doesn't end a native call
@Timeout(value = 60, threadMode = Timeout.ThreadMode.SEPARATE_THREAD)
class LifecycleTest {
    private static final String HOST = "127.0.0.1";
    private static final UByte UNIT = ubyte(1);
    private static final RequestParam PARAM = new RequestParam(UNIT, Duration.ofSeconds(5));
    private static final AddressRange FIRST = new AddressRange(ushort(0), ushort(1));

    private static class ThrowingWriteHandler implements WriteHandler {
        @Override
        public WriteResult writeSingleCoil(UShort index, boolean value, Database database) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public WriteResult writeSingleRegister(UShort index, UShort value, Database database) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public WriteResult writeMultipleCoils(UShort start, List<BitValue> it, Database database) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public WriteResult writeMultipleRegisters(UShort start, List<RegisterValue> it, Database database) {
            throw new IllegalStateException("on purpose");
        }
    }

    /** Allows reads of coils, and throws for anything else */
    private static class ThrowingAuthorizationHandler implements AuthorizationHandler {
        @Override
        public Authorization readCoils(UByte unitId, AddressRange range, String role) {
            return Authorization.ALLOW;
        }

        @Override
        public Authorization readDiscreteInputs(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization readHoldingRegisters(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization readInputRegisters(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization writeSingleCoil(UByte unitId, UShort index, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization writeSingleRegister(UByte unitId, UShort index, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization writeMultipleCoils(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }

        @Override
        public Authorization writeMultipleRegisters(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }
    }

    private static DeviceMap deviceMap() {
        DeviceMap map = new DeviceMap();
        map.addEndpoint(UNIT, new ThrowingWriteHandler(), db -> {
            db.addCoil(ushort(0), true);
            db.addDiscreteInput(ushort(0), true);
        });
        return map;
    }

    private static Server tcpServer(Runtime runtime, int port, DeviceMap map) {
        return Server.createTcp(runtime, HOST, ushort(port), AddressFilter.any(), ushort(1), map, DecodeLevel.nothing());
    }

    private static Client tcpClient(Runtime runtime, int port, ClientStateListener listener) {
        return Client.createTcp(runtime, new TcpClientConfig(HOST, ushort(port)), listener);
    }

    private static class Listener implements ClientStateListener {
        final CountDownLatch connected = new CountDownLatch(1);
        final CountDownLatch disconnected = new CountDownLatch(1);

        @Override
        public void onChange(ClientState state) {
            if (state == ClientState.CONNECTED) {
                connected.countDown();
            } else if (connected.getCount() == 0) {
                disconnected.countDown();
            }
        }
    }

    /** A device that holds its server, as an application's may */
    private static class Device extends ThrowingWriteHandler {
        Server server;
    }

    private static WeakReference<Server> shutDownServerOfDevice(Runtime runtime) {
        Device device = new Device();
        DeviceMap map = new DeviceMap();
        map.addEndpoint(UNIT, device, db -> { });
        device.server = tcpServer(runtime, 50024, map);
        device.server.shutdown();
        return new WeakReference<>(device.server);
    }

    private static void assertFails(CompletableFuture<?> request, RequestError error) {
        assertThatThrownBy(() -> request.get())
                .isInstanceOf(ExecutionException.class)
                .extracting("cause.error")
                .isEqualTo(error);
    }

    private static void assertRefused(ParamError error, Runnable call) {
        assertThatThrownBy(call::run).isInstanceOf(ParamException.class).extracting("error").isEqualTo(error);
    }

    private static String cert(String name) {
        Path dir = Path.of("").toAbsolutePath();
        while (dir != null && !Files.exists(dir.resolve("certs/ca_chain"))) {
            dir = dir.getParent();
        }
        assertThat(dir).as("a directory above that holds certs/ca_chain").isNotNull();
        return dir.resolve("certs/ca_chain").resolve(name).toString();
    }

    private static TlsIdentityFiles identity(String name) {
        return new TlsIdentityFiles(cert(name + "_cert.pem"), cert(name + "_key.pem"));
    }

    @Test
    void aWriteHandlerThatThrowsFailsTheWrite() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Server server = tcpServer(runtime, 50020, deviceMap());
        Listener listener = new Listener();
        Client client = tcpClient(runtime, 50020, listener);
        client.enable();
        listener.connected.await();

        assertFails(client.writeSingleCoil(PARAM, new BitValue(ushort(0), false)), RequestError.MODBUS_EXCEPTION_SERVER_DEVICE_FAILURE);
        // the server goes on
        assertThat(client.readCoils(PARAM, FIRST).get().get(0).value).isTrue();

        server.shutdown();
        listener.disconnected.await();
        client.shutdown();
        runtime.shutdown();
    }

    @Test
    void aServerWhoseHandlerHoldsItIsCollectedAfterItsShutdown() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        WeakReference<Server> server = shutDownServerOfDevice(runtime);
        while (server.get() != null) {
            System.gc();
            Thread.sleep(10);
        }
        runtime.shutdown();
    }

    @Test
    void anAuthorizationHandlerThatThrowsDeniesTheRequest() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Server server = Server.createTlsWithAuthz(runtime, HOST, ushort(50021), AddressFilter.any(), ushort(1), deviceMap(),
                TlsServerConfig.trustCa(cert("ca_cert.pem"), identity("server"), MinTlsVersion.V12),
                new ThrowingAuthorizationHandler(), DecodeLevel.nothing());
        Listener listener = new Listener();
        TlsClientConfig tlsConfig = TlsClientConfig.trustCaAnyName(cert("ca_cert.pem"), identity("client"), MinTlsVersion.V12);
        Client client = Client.createTls(runtime, new TcpClientConfig(HOST, ushort(50021)), tlsConfig, listener);
        client.enable();
        listener.connected.await();

        assertFails(client.readDiscreteInputs(PARAM, FIRST), RequestError.MODBUS_EXCEPTION_ILLEGAL_FUNCTION);
        assertThat(client.readCoils(PARAM, FIRST).get().get(0).value).isTrue();

        client.shutdown();
        server.shutdown();
        runtime.shutdown();
    }

    // catches a factory that treats a pinned certificate as an authority: neither one issued itself
    @Test
    void aClientAndAServerThatPinEachOthersCertificateConnect() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Server server = Server.createTls(runtime, HOST, ushort(50025), AddressFilter.any(), ushort(1), deviceMap(),
                TlsServerConfig.pinCertificate(cert("client_cert.pem"), identity("server"), MinTlsVersion.V12), DecodeLevel.nothing());
        TlsClientConfig tlsConfig = TlsClientConfig.pinCertificate(cert("server_cert.pem"), identity("client"), MinTlsVersion.V12);
        Listener listener = new Listener();
        Client client = Client.createTls(runtime, new TcpClientConfig(HOST, ushort(50025)), tlsConfig, listener);
        client.enable();
        listener.connected.await();

        // the server has accepted the client's certificate once it answers
        assertThat(client.readCoils(PARAM, FIRST).get().get(0).value).isTrue();

        client.shutdown();
        server.shutdown();
        runtime.shutdown();
    }

    @Test
    void aClientAndAServerCanBeUsedAfterTheirShutdown() {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Server server = tcpServer(runtime, 50022, deviceMap());
        Client client = tcpClient(runtime, 50022, state -> { });

        client.shutdown();
        client.shutdown();
        client.enable();
        client.disable();
        client.setDecodeLevel(DecodeLevel.nothing());
        assertRefused(ParamError.SHUTDOWN, () -> client.readCoils(PARAM, FIRST));

        server.shutdown();
        server.shutdown();
        server.setDecodeLevel(DecodeLevel.nothing());
        assertRefused(ParamError.SHUTDOWN, () -> server.updateDatabase(UNIT, db -> { }));
        runtime.shutdown();
    }

    @Test
    void aStoppedRuntimeRefusesNewObjectsAndStopsExistingOnes() {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Client client = tcpClient(runtime, 50023, state -> { });
        Server stopped = tcpServer(runtime, 50023, deviceMap());
        runtime.shutdown();
        runtime.shutdown();

        assertRefused(ParamError.SHUTDOWN, () -> client.readCoils(PARAM, FIRST));
        client.enable();
        client.shutdown();
        boolean[] coil = {false};
        stopped.updateDatabase(UNIT, db -> coil[0] = db.getCoil(ushort(0)));
        assertThat(coil[0]).isTrue();
        stopped.shutdown();
        assertRefused(ParamError.RUNTIME_DESTROYED, () -> tcpClient(runtime, 50023, state -> { }));

        // the refused server left the map as it was
        DeviceMap map = deviceMap();
        assertRefused(ParamError.RUNTIME_DESTROYED, () -> tcpServer(runtime, 50023, map));
        Runtime other = new Runtime(new RuntimeConfig());
        Server server = tcpServer(other, 50023, map);
        server.updateDatabase(UNIT, db -> { });
        other.shutdown();
    }
}
