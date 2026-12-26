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

    /** Allows reads of coils, throws for discrete inputs, and doesn't implement the rest */
    private static class PartialAuthorizationHandler implements AuthorizationHandler {
        @Override
        public Authorization readCoils(UByte unitId, AddressRange range, String role) {
            return Authorization.ALLOW;
        }

        @Override
        public Authorization readDiscreteInputs(UByte unitId, AddressRange range, String role) {
            throw new IllegalStateException("on purpose");
        }
    }

    /** A map with one device, whose first points are true */
    private static DeviceMap deviceMap() {
        DeviceMap map = new DeviceMap();
        addDevice(map, new ThrowingWriteHandler());
        return map;
    }

    private static Device addDevice(DeviceMap map, WriteHandler handler) {
        Device device = map.addDevice(UNIT, handler);
        device.transaction(db -> {
            db.addCoil(ushort(0), true);
            db.addDiscreteInput(ushort(0), true);
        });
        return device;
    }

    private static TcpServerConfig serverConfig() {
        return new TcpServerConfig(HOST, ushort(0));
    }

    private static Client tcpClient(Runtime runtime, UShort port, ClientStateListener listener) {
        return Client.createTcp(runtime, new TcpClientConfig(HOST, port), listener);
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

    /** A running server with its device, and a handler that only native code holds */
    private static class Stoppable {
        final Device device;
        final Server server;
        final WeakReference<WriteHandler> handler;

        Stoppable(Runtime runtime) {
            WriteHandler handler = new ThrowingWriteHandler();
            DeviceMap map = new DeviceMap();
            this.device = addDevice(map, handler);
            this.server = Server.startTcp(runtime, serverConfig(), map);
            this.handler = new WeakReference<>(handler);
        }

        void awaitRelease() throws InterruptedException {
            while (handler.get() != null) {
                System.gc();
                Thread.sleep(10);
            }
            // both were held all along, and still work
            device.transaction(db -> { });
            server.shutdown();
        }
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
        Server server = Server.startTcp(runtime, serverConfig(), deviceMap());
        Listener listener = new Listener();
        Client client = tcpClient(runtime, server.getLocalPort(), listener);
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

    // both catch a device or a server that keeps the write handler: in an application, that handler may
    // refer to them, and none would ever be collected
    @Test
    void aServerReleasesItsHandlerAfterItsShutdown() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Stoppable stoppable = new Stoppable(runtime);
        stoppable.server.shutdown();
        stoppable.awaitRelease();
        runtime.shutdown();
    }

    @Test
    void aServerReleasesItsHandlerAfterARuntimeShutdown() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Stoppable stoppable = new Stoppable(runtime);
        runtime.shutdown();
        stoppable.awaitRelease();
    }

    @Test
    void anAuthorizationThatThrowsOrIsntWrittenDeniesTheRequest() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        TlsServerConfig serverTls = TlsServerConfig.trustCa(cert("ca_cert.pem"), identity("server"), MinTlsVersion.V12);
        Server server = Server.startTlsWithAuthorization(runtime, serverConfig(), serverTls, deviceMap(), new PartialAuthorizationHandler());
        Listener listener = new Listener();
        TlsClientConfig tlsConfig = TlsClientConfig.trustCaAnyName(cert("ca_cert.pem"), identity("client"), MinTlsVersion.V12);
        Client client = Client.createTls(runtime, new TcpClientConfig(HOST, server.getLocalPort()), tlsConfig, listener);
        client.enable();
        listener.connected.await();

        assertFails(client.readDiscreteInputs(PARAM, FIRST), RequestError.MODBUS_EXCEPTION_ILLEGAL_FUNCTION);
        // an authorized one fails with an illegal data address, since there are no registers
        assertFails(client.readHoldingRegisters(PARAM, FIRST), RequestError.MODBUS_EXCEPTION_ILLEGAL_FUNCTION);
        assertThat(client.readCoils(PARAM, FIRST).get().get(0).value).isTrue();

        client.shutdown();
        server.shutdown();
        runtime.shutdown();
    }

    // catches a factory that treats a pinned certificate as an authority: neither one issued itself
    @Test
    void aClientAndAServerThatPinEachOthersCertificateConnect() throws Exception {
        Runtime runtime = new Runtime(new RuntimeConfig());
        TlsServerConfig serverTls = TlsServerConfig.pinCertificate(cert("client_cert.pem"), identity("server"), MinTlsVersion.V12);
        Server server = Server.startTls(runtime, serverConfig(), serverTls, deviceMap());
        TlsClientConfig tlsConfig = TlsClientConfig.pinCertificate(cert("server_cert.pem"), identity("client"), MinTlsVersion.V12);
        Listener listener = new Listener();
        Client client = Client.createTls(runtime, new TcpClientConfig(HOST, server.getLocalPort()), tlsConfig, listener);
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
        Server server = Server.startTcp(runtime, serverConfig(), deviceMap());
        UShort port = server.getLocalPort();
        Client client = tcpClient(runtime, port, state -> { });

        client.shutdown();
        client.shutdown();
        client.enable();
        client.disable();
        client.setDecodeLevel(DecodeLevel.nothing());
        assertRefused(ParamError.SHUTDOWN, () -> client.readCoils(PARAM, FIRST));

        server.shutdown();
        server.shutdown();
        server.setDecodeLevel(DecodeLevel.nothing());
        assertThat(server.getLocalPort()).isEqualTo(port);
        runtime.shutdown();
    }

    @Test
    void aStoppedRuntimeRefusesNewObjectsAndStopsExistingOnes() {
        Runtime runtime = new Runtime(new RuntimeConfig());
        Client client = tcpClient(runtime, ushort(50023), state -> { });
        DeviceMap usedMap = new DeviceMap();
        Device device = addDevice(usedMap, new ThrowingWriteHandler());
        Server stopped = Server.startTcp(runtime, serverConfig(), usedMap);
        runtime.shutdown();
        runtime.shutdown();

        assertRefused(ParamError.SHUTDOWN, () -> client.readCoils(PARAM, FIRST));
        client.enable();
        client.shutdown();
        boolean[] coil = {false};
        device.transaction(db -> coil[0] = db.getCoil(ushort(0)));
        assertThat(coil[0]).isTrue();
        stopped.shutdown();
        assertRefused(ParamError.RUNTIME_DESTROYED, () -> tcpClient(runtime, ushort(50023), state -> { }));

        // the refused start left the map as it was
        DeviceMap map = deviceMap();
        assertRefused(ParamError.RUNTIME_DESTROYED, () -> Server.startTcp(runtime, serverConfig(), map));
        Runtime other = new Runtime(new RuntimeConfig());
        Server.startTcp(other, serverConfig(), map).shutdown();
        other.shutdown();
    }
}
