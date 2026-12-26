// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

package io.stepfunc.rodbus.tests;

import io.stepfunc.rodbus.*;
import io.stepfunc.rodbus.Runtime;
import org.joou.*;
import org.junit.jupiter.api.Test;

import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.BlockingQueue;
import java.util.concurrent.ExecutionException;
import java.util.stream.Collectors;

import static org.assertj.core.api.Assertions.assertThat;
import static org.assertj.core.api.Assertions.assertThatThrownBy;
import static org.joou.Unsigned.*;

class IntegrationTest {
    static final UByte UNIT_ID = ubyte(1);
    static final Duration TIMEOUT = Duration.ofSeconds(1);
    static final int NUM_POINTS = 10;
    static final String ENDPOINT = "127.0.0.1";

    /** Stores every write, and keeps what it received for the test to check */
    static class TestWriteHandler implements WriteHandler {
        final List<String> received = Collections.synchronizedList(new ArrayList<>());

        private WriteResult store(String write) {
            received.add(write);
            return WriteResult.store();
        }

        @Override
        public WriteResult writeSingleCoil(UShort index, boolean value, Database database) {
            return store("coil " + index + "=" + value);
        }

        @Override
        public WriteResult writeSingleRegister(UShort index, UShort value, Database database) {
            return store("register " + index + "=" + value);
        }

        @Override
        public WriteResult writeMultipleCoils(UShort start, List<BitValue> it, Database database) {
            return store("coils from " + start + ": " + it.stream().map(x -> x.index + "=" + x.value).collect(Collectors.joining(" ")));
        }

        @Override
        public WriteResult writeMultipleRegisters(UShort start, List<RegisterValue> it, Database database) {
            return store("registers from " + start + ": " + it.stream().map(x -> x.index + "=" + x.value).collect(Collectors.joining(" ")));
        }
    }

    static class BlockingClientStateListener implements ClientStateListener {
        BlockingQueue<ClientState> states = new ArrayBlockingQueue<>(10);
        public void waitForState(ClientState state) throws InterruptedException {
            while(true) {
                if(this.states.take() == state) {
                    return;
                }
            }
        }

        @Override
        public void onChange(ClientState state) {
            try {
                states.put(state);
            }
            catch (InterruptedException ignored) {

            }
        }
    }

    @Test
    void clientAndServerCommunication() throws ExecutionException, InterruptedException {
        final RuntimeConfig runtimeConfig = new RuntimeConfig();
        Runtime runtime = new Runtime(runtimeConfig);

        final DeviceMap deviceMap = new DeviceMap();
        final TestWriteHandler handler = new TestWriteHandler();
        final Device device = deviceMap.addDevice(UNIT_ID, handler);
        device.transaction(db -> {
            for(int i = 0; i < NUM_POINTS; i++) {
                db.addCoil(ushort(i), false);
                db.addDiscreteInput(ushort(i), false);
                db.addHoldingRegister(ushort(i), ushort(0));
                db.addInputRegister(ushort(i), ushort(0));
            }
        });

        final BlockingClientStateListener listener = new BlockingClientStateListener();

        final Server server = Server.startTcp(runtime, new TcpServerConfig(ENDPOINT, ushort(0)), deviceMap);
        final Client client = Client.createTcp(runtime, new TcpClientConfig(ENDPOINT, server.getLocalPort()), listener);

        client.enable();

        // wait for connection
        listener.waitForState(ClientState.CONNECTED);

        // Set a unique pattern to test reads
        device.transaction(db -> {
            db.updateDiscreteInput(ushort(3), true);
            db.updateInputRegister(ushort(4), ushort(42));
        });

        testReadDiscreteInputs(client);
        testReadInputRegisters(client);
        testWriteSingleCoil(client);
        testWriteSingleRegister(client);
        testWriteMultipleCoils(client);
        testWriteMultipleRegisters(client);

        assertThat(handler.received).containsExactly(
                "coil 1=true",
                "register 1=22",
                "coils from 4: 4=true 5=false 6=true",
                "registers from 4: 4=51966 5=21 6=65535");

        // also keeps both reachable until here: one that is collected stops
        client.shutdown();
        server.shutdown();
        runtime.shutdown();
    }

    private void testReadDiscreteInputs(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);
        AddressRange range = new AddressRange(ushort(2), ushort(3));

        List<BitValue> result = client.readDiscreteInputs(param, range).get();

        assertThat(result).hasSize(3);
        assertThat(result.get(0).index).isEqualTo(ushort(2));
        assertThat(result.get(0).value).isFalse();
        assertThat(result.get(1).index).isEqualTo(ushort(3));
        assertThat(result.get(1).value).isTrue();
        assertThat(result.get(2).index).isEqualTo(ushort(4));
        assertThat(result.get(2).value).isFalse();

        // ======

        assertThatThrownBy(() -> {
            range.start = ushort(9);
            range.count = ushort(2);
            client.readDiscreteInputs(param, range).get();
        }).isInstanceOf(ExecutionException.class).extracting("getCause.error").isEqualTo(RequestError.MODBUS_EXCEPTION_ILLEGAL_DATA_ADDRESS);
    }

    private void testReadInputRegisters(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);
        AddressRange range = new AddressRange(ushort(3), ushort(3));

        List<RegisterValue> result = client.readInputRegisters(param, range).get();

        assertThat(result).hasSize(3);
        assertThat(result.get(0).index).isEqualTo(ushort(3));
        assertThat(result.get(0).value).isEqualTo(ushort(0));
        assertThat(result.get(1).index).isEqualTo(ushort(4));
        assertThat(result.get(1).value).isEqualTo(ushort(42));
        assertThat(result.get(2).index).isEqualTo(ushort(5));
        assertThat(result.get(2).value).isEqualTo(ushort(0));

        // ======

        assertThatThrownBy(() -> {
            range.start = ushort(10);
            range.count = ushort(1);
            client.readInputRegisters(param, range).get();
        }).isInstanceOf(ExecutionException.class).extracting("getCause.error").isEqualTo(RequestError.MODBUS_EXCEPTION_ILLEGAL_DATA_ADDRESS);
    }

    private void testWriteSingleCoil(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);
        BitValue bit = new BitValue(ushort(1), true);

        client.writeSingleCoil(param, bit).get();

        // ======

        AddressRange range = new AddressRange(ushort(0), ushort(2));

        List<BitValue> readResult = client.readCoils(param, range).get();

        assertThat(readResult).hasSize(2);
        assertThat(readResult.get(0).index).isEqualTo(ushort(0));
        assertThat(readResult.get(0).value).isFalse();
        assertThat(readResult.get(1).index).isEqualTo(ushort(1));
        assertThat(readResult.get(1).value).isTrue();
    }

    private void testWriteSingleRegister(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);
        RegisterValue register = new RegisterValue(ushort(1), ushort(22));

        client.writeSingleRegister(param, register).get();

        // ======

        AddressRange range = new AddressRange(ushort(0), ushort(2));

        List<RegisterValue> readResult = client.readHoldingRegisters(param, range).get();

        assertThat(readResult).hasSize(2);
        assertThat(readResult.get(0).index).isEqualTo(ushort(0));
        assertThat(readResult.get(0).value).isEqualTo(ushort(0));
        assertThat(readResult.get(1).index).isEqualTo(ushort(1));
        assertThat(readResult.get(1).value).isEqualTo(ushort(22));
    }

    private void testWriteMultipleCoils(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);

        client.writeMultipleCoils(param, ushort(4), Arrays.asList(true, false, true)).get();

        // ======

        AddressRange range = new AddressRange(ushort(4), ushort(3));

        List<BitValue> readResult = client.readCoils(param, range).get();

        assertThat(readResult).hasSize(3);
        assertThat(readResult.get(0).index).isEqualTo(ushort(4));
        assertThat(readResult.get(0).value).isTrue();
        assertThat(readResult.get(1).index).isEqualTo(ushort(5));
        assertThat(readResult.get(1).value).isFalse();
        assertThat(readResult.get(2).index).isEqualTo(ushort(6));
        assertThat(readResult.get(2).value).isTrue();
    }

    private void testWriteMultipleRegisters(Client client) throws ExecutionException, InterruptedException {
        RequestParam param = new RequestParam(UNIT_ID, TIMEOUT);

        client.writeMultipleRegisters(param, ushort(4), Arrays.asList(ushort(0xCAFE), ushort(21), ushort(0xFFFF))).get();

        // ======

        AddressRange range = new AddressRange(ushort(4), ushort(3));

        List<RegisterValue> readResult = client.readHoldingRegisters(param, range).get();

        assertThat(readResult).hasSize(3);
        assertThat(readResult.get(0).index).isEqualTo(ushort(4));
        assertThat(readResult.get(0).value).isEqualTo(ushort(0xCAFE));
        assertThat(readResult.get(1).index).isEqualTo(ushort(5));
        assertThat(readResult.get(1).value).isEqualTo(ushort(21));
        assertThat(readResult.get(2).index).isEqualTo(ushort(6));
        assertThat(readResult.get(2).value).isEqualTo(ushort(0xFFFF));
    }
}
