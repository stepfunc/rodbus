// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.VisualStudio.TestTools.UnitTesting;
using rodbus;

namespace rodbus_tests
{
    /// <summary>What happens after a shutdown, and when a callback throws</summary>
    [TestClass]
    public class LifecycleTest
    {
        private const string Host = "127.0.0.1";
        private const byte Unit = 1;
        private static readonly TimeSpan Limit = TimeSpan.FromSeconds(30);
        private static readonly RequestParam Param = new RequestParam(Unit, TimeSpan.FromSeconds(5));
        private static readonly AddressRange First = new AddressRange(0, 1);

        private class ThrowingWriteHandler : IWriteHandler
        {
            public WriteResult WriteSingleCoil(ushort index, bool value, Database database) => throw new InvalidOperationException("on purpose");
            public WriteResult WriteSingleRegister(ushort index, ushort value, Database database) => throw new InvalidOperationException("on purpose");
            public WriteResult WriteMultipleCoils(ushort start, ICollection<BitValue> it, Database database) => throw new InvalidOperationException("on purpose");
            public WriteResult WriteMultipleRegisters(ushort start, ICollection<RegisterValue> it, Database database) => throw new InvalidOperationException("on purpose");
        }

        /// <summary>Allows reads of coils, and throws for anything else</summary>
        private class ThrowingAuthorizationHandler : IAuthorizationHandler
        {
            public Authorization ReadCoils(byte unitId, AddressRange range, string role) => Authorization.Allow;
            public Authorization ReadDiscreteInputs(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
            public Authorization ReadHoldingRegisters(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
            public Authorization ReadInputRegisters(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
            public Authorization WriteSingleCoil(byte unitId, ushort index, string role) => throw new InvalidOperationException("on purpose");
            public Authorization WriteSingleRegister(byte unitId, ushort index, string role) => throw new InvalidOperationException("on purpose");
            public Authorization WriteMultipleCoils(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
            public Authorization WriteMultipleRegisters(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
        }

        private class Listener : IClientStateListener
        {
            private readonly TaskCompletionSource connected = new(TaskCreationOptions.RunContinuationsAsynchronously);
            private readonly TaskCompletionSource disconnected = new(TaskCreationOptions.RunContinuationsAsynchronously);

            public Task Connected => connected.Task.WaitAsync(Limit);
            public Task Disconnected => disconnected.Task.WaitAsync(Limit);

            public void OnChange(ClientState state)
            {
                if (state == ClientState.Connected)
                {
                    connected.TrySetResult();
                }
                else if (connected.Task.IsCompleted)
                {
                    disconnected.TrySetResult();
                }
            }
        }

        /// <summary>A device that holds its server, as an application's may</summary>
        private class Device : ThrowingWriteHandler
        {
            public Server Server;
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        private static WeakReference ShutDownServerOfDevice(Runtime runtime)
        {
            var device = new Device();
            var map = new DeviceMap();
            map.AddEndpoint(Unit, device, db => { });
            device.Server = CreateServer(runtime, 50034, map);
            device.Server.Shutdown();
            return new WeakReference(device.Server);
        }

        private static DeviceMap CreateMap()
        {
            var map = new DeviceMap();
            map.AddEndpoint(Unit, new ThrowingWriteHandler(), db =>
            {
                db.AddCoil(0, true);
                db.AddDiscreteInput(0, true);
            });
            return map;
        }

        private static Server CreateServer(Runtime runtime, ushort port, DeviceMap map) =>
            Server.CreateTcp(runtime, Host, port, AddressFilter.Any(), 1, map, DecodeLevel.Nothing());

        private static ClientChannel CreateClient(Runtime runtime, ushort port, Listener listener) =>
            ClientChannel.CreateTcp(runtime, Host, port, 10, new RetryStrategy(), DecodeLevel.Nothing(), listener);

        private static async Task AssertFails(Task request, RequestError error)
        {
            var ex = await Assert.ThrowsExceptionAsync<RequestException>(() => request.WaitAsync(Limit));
            Assert.AreEqual(error, ex.error);
        }

        private static void AssertRefused(ParamError error, Action call)
        {
            var ex = Assert.ThrowsException<ParamException>(call);
            Assert.AreEqual(error, ex.error);
        }

        private static string Cert(string name)
        {
            var dir = new DirectoryInfo(AppContext.BaseDirectory);
            while (dir != null && !Directory.Exists(Path.Combine(dir.FullName, "certs", "ca_chain")))
            {
                dir = dir.Parent;
            }
            Assert.IsNotNull(dir, "no directory above holds certs/ca_chain");
            return Path.Combine(dir.FullName, "certs", "ca_chain", name);
        }

        [TestMethod, Timeout(60_000)]
        public async Task AWriteHandlerThatThrowsFailsTheWrite()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var server = CreateServer(runtime, 50030, CreateMap());
            var listener = new Listener();
            var client = CreateClient(runtime, 50030, listener);
            client.Enable();
            await listener.Connected;

            await AssertFails(client.WriteSingleCoil(Param, new BitValue(0, false)), RequestError.ModbusExceptionServerDeviceFailure);
            // the server goes on
            Assert.IsTrue((await client.ReadCoils(Param, First).WaitAsync(Limit)).Single().Value);

            server.Shutdown();
            await listener.Disconnected;
            client.Shutdown();
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public void AServerWhoseHandlerHoldsItIsCollectedAfterItsShutdown()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var server = ShutDownServerOfDevice(runtime);
            while (server.IsAlive)
            {
                GC.Collect();
                GC.WaitForPendingFinalizers();
                Thread.Sleep(10);
            }
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public async Task AnAuthorizationHandlerThatThrowsDeniesTheRequest()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var server = Server.CreateTlsWithAuthz(runtime, Host, 50031, AddressFilter.Any(), 1, CreateMap(),
                new TlsServerConfig(Cert("ca_cert.pem"), Cert("server_cert.pem"), Cert("server_key.pem"), ""),
                new ThrowingAuthorizationHandler(), DecodeLevel.Nothing());
            var listener = new Listener();
            var client = ClientChannel.CreateTls(runtime, Host, 50031, 10, new RetryStrategy(),
                new TlsClientConfig("test.com", Cert("ca_cert.pem"), Cert("client_cert.pem"), Cert("client_key.pem"), ""),
                DecodeLevel.Nothing(), listener);
            client.Enable();
            await listener.Connected;

            await AssertFails(client.ReadDiscreteInputs(Param, First), RequestError.ModbusExceptionIllegalFunction);
            Assert.IsTrue((await client.ReadCoils(Param, First).WaitAsync(Limit)).Single().Value);

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public void AClientAndAServerCanBeUsedAfterTheirShutdown()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var server = CreateServer(runtime, 50032, CreateMap());
            var client = CreateClient(runtime, 50032, new Listener());

            client.Shutdown();
            client.Shutdown();
            client.Enable();
            client.Disable();
            client.SetDecodeLevel(DecodeLevel.Nothing());
            AssertRefused(ParamError.Shutdown, () => client.ReadCoils(Param, First));

            server.Shutdown();
            server.Shutdown();
            server.SetDecodeLevel(DecodeLevel.Nothing());
            AssertRefused(ParamError.Shutdown, () => server.UpdateDatabase(Unit, db => { }));
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public void AStoppedRuntimeRefusesNewObjectsAndStopsExistingOnes()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var client = CreateClient(runtime, 50033, new Listener());
            var stopped = CreateServer(runtime, 50033, CreateMap());
            runtime.Shutdown();
            runtime.Shutdown();

            AssertRefused(ParamError.Shutdown, () => client.ReadCoils(Param, First));
            client.Enable();
            client.Shutdown();
            var coil = false;
            stopped.UpdateDatabase(Unit, db => coil = db.GetCoil(0));
            Assert.IsTrue(coil);
            stopped.Shutdown();
            AssertRefused(ParamError.RuntimeDestroyed, () => CreateClient(runtime, 50033, new Listener()));

            // the refused server left the map as it was
            var map = CreateMap();
            AssertRefused(ParamError.RuntimeDestroyed, () => CreateServer(runtime, 50033, map));
            var other = new Runtime(new RuntimeConfig());
            var server = CreateServer(other, 50033, map);
            server.UpdateDatabase(Unit, db => { });
            other.Shutdown();
        }
    }
}
