// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.Sockets;
using System.Runtime.CompilerServices;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.VisualStudio.TestTools.UnitTesting;
using rodbus;
using Authorization = rodbus.Authorization;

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

        private static Client CreateClient(Runtime runtime, ushort port, Listener listener) =>
            Client.CreateTcp(runtime, new TcpClientConfig(Host, port), listener);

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

        private static string Cert(string directory, string name)
        {
            var dir = new DirectoryInfo(AppContext.BaseDirectory);
            while (dir != null && !Directory.Exists(Path.Combine(dir.FullName, "certs", directory)))
            {
                dir = dir.Parent;
            }
            Assert.IsNotNull(dir, $"no directory above holds certs/{directory}");
            return Path.Combine(dir.FullName, "certs", directory, name);
        }

        private static TlsIdentityFiles CaIdentity(string name) =>
            new TlsIdentityFiles(Cert("ca_chain", $"{name}_cert.pem"), Cert("ca_chain", $"{name}_key.pem"));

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
                TlsServerConfig.TrustCa(Cert("ca_chain", "ca_cert.pem"), CaIdentity("server"), MinTlsVersion.V12),
                new ThrowingAuthorizationHandler(), DecodeLevel.Nothing());
            var listener = new Listener();
            var tlsConfig = TlsClientConfig.TrustCa("test.com", Cert("ca_chain", "ca_cert.pem"), CaIdentity("client"), MinTlsVersion.V12);
            var client = Client.CreateTls(runtime, new TcpClientConfig(Host, 50031), tlsConfig, listener);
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

        /// <summary>
        /// Catches a client that uses its configuration up, and a zero that leaves the earlier limit or counts as one
        /// </summary>
        [TestMethod, Timeout(60_000)]
        public async Task AConfigCanBeChangedAndUsedAgain()
        {
            // its connections are never accepted, so nothing answers a request
            var silent = new TcpListener(IPAddress.Loopback, 0);
            silent.Start();
            var config = new TcpClientConfig(Host, (ushort)((IPEndPoint)silent.LocalEndpoint).Port);
            var runtime = new Runtime(new RuntimeConfig());
            var param = new RequestParam(Unit, TimeSpan.FromMilliseconds(100));

            var limitedListener = new Listener();
            config.SetMaxResponseTimeouts(1);
            var limited = Client.CreateTcp(runtime, config, limitedListener);
            var unlimitedListener = new Listener();
            config.SetMaxResponseTimeouts(0);
            var unlimited = Client.CreateTcp(runtime, config, unlimitedListener);
            limited.Enable();
            unlimited.Enable();
            await limitedListener.Connected;
            await unlimitedListener.Connected;

            await AssertFails(limited.ReadCoils(param, First), RequestError.ResponseTimeout);
            await limitedListener.Disconnected;

            await AssertFails(unlimited.ReadCoils(param, First), RequestError.ResponseTimeout);
            await AssertFails(unlimited.ReadCoils(param, First), RequestError.ResponseTimeout);
            Assert.IsFalse(unlimitedListener.Disconnected.IsCompleted);

            limited.Shutdown();
            unlimited.Shutdown();
            runtime.Shutdown();
            silent.Stop();
        }

        /// <summary>Catches a zero that leaves the queue at its default</summary>
        [TestMethod, Timeout(60_000)]
        public async Task AQueueOfZeroRequestsHoldsOne()
        {
            var silent = new TcpListener(IPAddress.Loopback, 0);
            silent.Start();
            var config = new TcpClientConfig(Host, (ushort)((IPEndPoint)silent.LocalEndpoint).Port);
            config.SetMaxQueuedRequests(0);
            var runtime = new Runtime(new RuntimeConfig());
            var listener = new Listener();
            var client = Client.CreateTcp(runtime, config, listener);
            client.Enable();
            await listener.Connected;

            var sent = client.ReadCoils(Param, First);
            // once the server has it, it's no longer in the queue
            using var connection = await silent.AcceptTcpClientAsync();
            await connection.GetStream().ReadExactlyAsync(new byte[1]);
            var queued = client.ReadCoils(Param, First);
            AssertRefused(ParamError.TooManyRequests, () => client.ReadCoils(Param, First));

            client.Shutdown();
            await AssertFails(sent, RequestError.Shutdown);
            await AssertFails(queued, RequestError.Shutdown);
            runtime.Shutdown();
            silent.Stop();
        }

        /// <summary>
        /// Catches a zero that leaves the earlier limit or counts as one millisecond, which fails every attempt
        /// </summary>
        [TestMethod, Timeout(60_000)]
        public async Task AZeroConnectTimeoutRemovesTheLimit()
        {
            if (!OperatingSystem.IsLinux())
            {
                Assert.Inconclusive("needs a system that ignores a connection attempt while the backlog is full");
            }
            using var full = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
            full.Bind(new IPEndPoint(IPAddress.Loopback, 0));
            full.Listen(0);
            var fillers = await FillBacklog(full.LocalEndPoint);

            var config = new TcpClientConfig(Host, (ushort)((IPEndPoint)full.LocalEndPoint).Port);
            var runtime = new Runtime(new RuntimeConfig());
            var limited = new FailedConnectListener();
            config.SetConnectTimeout(TimeSpan.FromMilliseconds(100));
            var limitedClient = Client.CreateTcp(runtime, config, limited);
            var unlimited = new FailedConnectListener();
            config.SetConnectTimeout(TimeSpan.Zero);
            var unlimitedClient = Client.CreateTcp(runtime, config, unlimited);
            limitedClient.Enable();
            unlimitedClient.Enable();

            await limited.Failed.Task.WaitAsync(Limit);
            await Task.Delay(TimeSpan.FromSeconds(1));
            Assert.IsFalse(unlimited.Failed.Task.IsCompleted);

            // also keeps them from being collected, and so stopped, before the check
            limitedClient.Shutdown();
            unlimitedClient.Shutdown();
            runtime.Shutdown();
            fillers.ForEach(socket => socket.Dispose());
        }

        private class FailedConnectListener : IClientStateListener
        {
            public readonly TaskCompletionSource Failed = new(TaskCreationOptions.RunContinuationsAsynchronously);

            public void OnChange(ClientState state)
            {
                if (state == ClientState.WaitAfterFailedConnect)
                {
                    Failed.TrySetResult();
                }
            }
        }

        /// <summary>Connect to an endpoint that accepts nothing until an attempt gets no answer</summary>
        private static async Task<List<Socket>> FillBacklog(EndPoint endpoint)
        {
            var sockets = new List<Socket>();
            Task attempt;
            do
            {
                var socket = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
                sockets.Add(socket);
                attempt = socket.ConnectAsync(endpoint);
                await Task.WhenAny(attempt, Task.Delay(500));
            } while (attempt.IsCompleted);
            return sockets;
        }

        /// <summary>Catches the files or the password reaching the wrong argument, or not at all</summary>
        [TestMethod]
        public void AnEncryptedKeyNeedsItsPassword()
        {
            var peer = Cert("self_signed", "entity1_cert.pem");
            var certificate = Cert("self_signed", "entity2_cert.pem");
            var key = Cert("self_signed", "entity2_key_encrypted.pem");

            TlsClientConfig.PinCertificate(peer, new TlsIdentityFiles(certificate, key, "password"), MinTlsVersion.V12);
            AssertRefused(ParamError.BadTlsConfig, () => TlsClientConfig.PinCertificate(peer, new TlsIdentityFiles(certificate, key), MinTlsVersion.V12));
        }
    }
}
