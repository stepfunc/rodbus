// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

using Microsoft.VisualStudio.TestTools.UnitTesting;

using rodbus;
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.Linq;

namespace rodbus_tests
{
    /// <summary>Stores every write, and keeps what it received for the test to check</summary>
    class WriteHandler : IWriteHandler
    {
        public readonly ConcurrentQueue<string> Received = new();

        private WriteResult Store(string received)
        {
            Received.Enqueue(received);
            return WriteResult.Store();
        }

        public WriteResult WriteSingleCoil(ushort index, bool value, Database database) => Store($"coil {index}={value}");
        public WriteResult WriteSingleRegister(ushort index, ushort value, Database database) => Store($"register {index}={value}");
        public WriteResult WriteMultipleCoils(ushort start, ICollection<BitValue> it, Database database) =>
            Store($"coils from {start}: {string.Join(" ", it.Select(x => $"{x.Index}={x.Value}"))}");
        public WriteResult WriteMultipleRegisters(ushort start, ICollection<RegisterValue> it, Database database) =>
            Store($"registers from {start}: {string.Join(" ", it.Select(x => $"{x.Index}={x.Value}"))}");
    }

    class ClientStateListener : IClientStateListener
    {
        private readonly BlockingCollection<ClientState> states = new();

        public void WaitForState(ClientState state)
        {
            while(true)
            {
                if(states.Take() == state)
                {
                    return;
                }
            }
        }

        public void OnChange(ClientState state)
        {
            states.Add(state);
        }
    }

    [TestClass]
    public class IntegrationTest
    {
        private static readonly byte UNIT_ID = 1;
        private static readonly ushort NUM_POINTS = 10;
        private static readonly string ENDPOINT = "127.0.0.1";
        private static readonly RequestParam param = new RequestParam(UNIT_ID, TimeSpan.FromSeconds(1));

        static void TestReadDiscreteInputs(Client client)
        {
            var result = client.ReadDiscreteInputs(param, new AddressRange(2, 3)).Result.ToList();
            Assert.AreEqual(3, result.Count);
            Assert.AreEqual(2, result[0].Index);
            Assert.AreEqual(false, result[0].Value);
            Assert.AreEqual(3, result[1].Index);
            Assert.AreEqual(true, result[1].Value);
            Assert.AreEqual(4, result[2].Index);
            Assert.AreEqual(false, result[2].Value);

            try
            {
                client.ReadDiscreteInputs(param, new AddressRange(9, 2)).Wait();
                Assert.Fail("reading invalid address range did not fail");
            }
            catch (AggregateException ex)
            {
                Assert.AreEqual(RequestError.ModbusExceptionIllegalDataAddress, (ex.InnerException as RequestException).error);
            }
        }

        static void TestReadInputRegisters(Client client)
        {
            var result = client.ReadInputRegisters(param, new AddressRange(3, 3)).Result.ToList();
            Assert.AreEqual(3, result.Count);
            Assert.AreEqual(3, result[0].Index);
            Assert.AreEqual(0, result[0].Value);
            Assert.AreEqual(4, result[1].Index);
            Assert.AreEqual(42, result[1].Value);
            Assert.AreEqual(5, result[2].Index);
            Assert.AreEqual(0, result[2].Value);

            try
            {
                client.ReadInputRegisters(param, new AddressRange(10, 1)).Wait();
                Assert.Fail("reading invalid address range did not fail");
            }
            catch(AggregateException ex)
            {
                Assert.AreEqual(RequestError.ModbusExceptionIllegalDataAddress, (ex.InnerException as RequestException).error);
            }
        }

        static void TestWriteSingleCoil(Client client)
        {
            client.WriteSingleCoil(param, new BitValue(1, true)).Wait();

            var result = client.ReadCoils(param, new AddressRange(0, 2)).Result.ToList();
            Assert.AreEqual(2, result.Count);
            Assert.AreEqual(0, result[0].Index);
            Assert.AreEqual(false, result[0].Value);
            Assert.AreEqual(1, result[1].Index);
            Assert.AreEqual(true, result[1].Value);
        }

        static void TestWriteSingleRegister(Client client)
        {
            client.WriteSingleRegister(param, new RegisterValue(1, 22)).Wait();

            var result = client.ReadHoldingRegisters(param, new AddressRange(0, 2)).Result.ToList();
            Assert.AreEqual(2, result.Count);
            Assert.AreEqual(0, result[0].Index);
            Assert.AreEqual(0, result[0].Value);
            Assert.AreEqual(1, result[1].Index);
            Assert.AreEqual(22, result[1].Value);
        }

        static void TestWriteMultipeCoils(Client client)
        {
            client.WriteMultipleCoils(param, 4, new List<bool> { true, false, true }).Wait();

            var result = client.ReadCoils(param, new AddressRange(4, 3)).Result.ToList();
            Assert.AreEqual(3, result.Count);
            Assert.AreEqual(4, result[0].Index);
            Assert.AreEqual(true, result[0].Value);
            Assert.AreEqual(5, result[1].Index);
            Assert.AreEqual(false, result[1].Value);
            Assert.AreEqual(6, result[2].Index);
            Assert.AreEqual(true, result[2].Value);
        }

        static void TestWriteMultipeRegisters(Client client)
        {
            client.WriteMultipleRegisters(param, 4, new List<ushort> { 0xCAFE, 21, 0xFFFF }).Wait();

            var result = client.ReadHoldingRegisters(param, new AddressRange(4, 3)).Result.ToList();
            Assert.AreEqual(3, result.Count);
            Assert.AreEqual(4, result[0].Index);
            Assert.AreEqual(0xCAFE, result[0].Value);
            Assert.AreEqual(5, result[1].Index);
            Assert.AreEqual(21, result[1].Value);
            Assert.AreEqual(6, result[2].Index);
            Assert.AreEqual(0xFFFF, result[2].Value);
        }

        [TestMethod]
        public void ClientAndServerCommunication()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var map = new DeviceMap();
            var handler = new WriteHandler();
            var device = map.AddDevice(UNIT_ID, handler);
            device.Transaction(db =>
            {
                for (ushort i = 0; i < NUM_POINTS; ++i)
                {
                    db.AddCoil(i, false);
                    db.AddDiscreteInput(i, false);
                    db.AddHoldingRegister(i, 0);
                    db.AddInputRegister(i, 0);
                }
            });

            var listener = new ClientStateListener();
            var server = Server.StartTcp(runtime, new TcpServerConfig(ENDPOINT, 0), map);
            var client = Client.CreateTcp(runtime, new TcpClientConfig(ENDPOINT, server.GetLocalPort()), listener);

            client.Enable();
            listener.WaitForState(ClientState.Connected);

            // set a unique pattern to test reads
            device.Transaction(db =>
            {
                db.UpdateDiscreteInput(3, true);
                db.UpdateInputRegister(4, 42);
            });

            TestReadDiscreteInputs(client);
            TestReadInputRegisters(client);
            TestWriteSingleCoil(client);
            TestWriteSingleRegister(client);
            TestWriteMultipeCoils(client);
            TestWriteMultipeRegisters(client);

            CollectionAssert.AreEqual(new[]
            {
                "coil 1=True",
                "register 1=22",
                "coils from 4: 4=True 5=False 6=True",
                "registers from 4: 4=51966 5=21 6=65535",
            }, handler.Received);

            // also keeps both reachable until here: one that is collected stops
            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }
    }
}
