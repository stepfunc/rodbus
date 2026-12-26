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
        private const string MissingPort = "/dev/no-such-port";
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
        /// Catches a client that uses its configuration up, a limit that counts as one, and a zero that leaves the
        /// earlier limit or counts as one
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
            config.SetMaxResponseTimeouts(2);
            var limited = Client.CreateTcp(runtime, config, limitedListener);
            var unlimitedListener = new Listener();
            config.SetMaxResponseTimeouts(0);
            var unlimited = Client.CreateTcp(runtime, config, unlimitedListener);
            limited.Enable();
            unlimited.Enable();
            await limitedListener.Connected;
            await unlimitedListener.Connected;

            // the second one would find no connection if the first had ended it
            await AssertFails(limited.ReadCoils(param, First), RequestError.ResponseTimeout);
            await AssertFails(limited.ReadCoils(param, First), RequestError.ResponseTimeout);
            await limitedListener.Disconnected;

            // one more than the earlier limit
            for (var i = 0; i < 3; ++i)
            {
                await AssertFails(unlimited.ReadCoils(param, First), RequestError.ResponseTimeout);
            }
            Assert.IsFalse(unlimitedListener.Disconnected.IsCompleted);

            limited.Shutdown();
            unlimited.Shutdown();
            runtime.Shutdown();
            silent.Stop();
        }

        /// <summary>Catches a zero that leaves the queue at its default, and a maximum that isn't applied</summary>
        [DataTestMethod, Timeout(60_000)]
        [DataRow(0, 1)]
        [DataRow(2, 2)]
        public void AQueueHoldsItsMaximum(int max, int held)
        {
            var tcpConfig = new TcpClientConfig(Host, 50035);
            tcpConfig.SetMaxQueuedRequests((ushort)max);
            var rtuConfig = new RtuClientConfig(MissingPort, new SerialPortSettings());
            rtuConfig.SetMaxQueuedRequests((ushort)max);
            var runtime = new Runtime(new RuntimeConfig());
            // a client reports its first state before it takes a request, so nothing leaves its queue until the release
            var listener = new BlockedListener();
            var clients = new[] { Client.CreateTcp(runtime, tcpConfig, listener), Client.CreateRtu(runtime, rtuConfig, listener) };
            try
            {
                foreach (var client in clients)
                {
                    for (var i = 0; i < held; ++i)
                    {
                        client.ReadCoils(Param, First);
                    }
                    AssertRefused(ParamError.TooManyRequests, () => client.ReadCoils(Param, First));
                }
            }
            finally
            {
                listener.Release.Set();
                runtime.Shutdown();
            }
        }

        private class BlockedListener : IClientStateListener, IPortStateListener
        {
            public readonly ManualResetEventSlim Release = new();

            public void OnChange(ClientState state) => Release.Wait();
            public void OnChange(PortState state) => Release.Wait();
        }

        /// <summary>Catches a retry strategy that isn't applied: the eighth wait of the default one starts after 45 seconds</summary>
        [TestMethod, Timeout(60_000)]
        public async Task ARetryStrategyReplacesTheDefault()
        {
            var delay = TimeSpan.FromMilliseconds(1);
            var strategy = new RetryStrategy().WithMinDelay(delay).WithMaxDelay(delay);
            // a port that is taken but doesn't listen refuses connections
            using var refusing = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
            refusing.Bind(new IPEndPoint(IPAddress.Loopback, 0));
            var tcpConfig = new TcpClientConfig(Host, (ushort)((IPEndPoint)refusing.LocalEndPoint).Port);
            tcpConfig.SetRetryStrategy(strategy);
            var rtuConfig = new RtuClientConfig(MissingPort, new SerialPortSettings());
            rtuConfig.SetRetryStrategy(strategy);

            var runtime = new Runtime(new RuntimeConfig());
            var tcpListener = new WaitListener(8);
            var tcpClient = Client.CreateTcp(runtime, tcpConfig, tcpListener);
            var rtuListener = new WaitListener(8);
            var rtuClient = Client.CreateRtu(runtime, rtuConfig, rtuListener);
            tcpClient.Enable();
            rtuClient.Enable();
            await tcpListener.Reached.Task.WaitAsync(Limit);
            await rtuListener.Reached.Task.WaitAsync(Limit);

            tcpClient.Shutdown();
            rtuClient.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>Tells when a client has waited to retry a number of times</summary>
        private class WaitListener : IClientStateListener, IPortStateListener
        {
            public readonly TaskCompletionSource Reached = new(TaskCreationOptions.RunContinuationsAsynchronously);
            private int remaining;

            public WaitListener(int waits)
            {
                remaining = waits;
            }

            public void OnChange(ClientState state) => Count(state == ClientState.WaitAfterFailedConnect);
            public void OnChange(PortState state) => Count(state == PortState.Wait);

            private void Count(bool waits)
            {
                if (waits && --remaining == 0)
                {
                    Reached.TrySetResult();
                }
            }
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
            var fillers = new List<Socket>();
            try
            {
                await FillBacklog(full.LocalEndPoint, fillers);

                var config = new TcpClientConfig(Host, (ushort)((IPEndPoint)full.LocalEndPoint).Port);
                var runtime = new Runtime(new RuntimeConfig());
                var limitedListener = new WaitListener(1);
                config.SetConnectTimeout(TimeSpan.FromMilliseconds(100));
                var limited = Client.CreateTcp(runtime, config, limitedListener);
                var unlimitedListener = new WaitListener(1);
                config.SetConnectTimeout(TimeSpan.Zero);
                var unlimited = Client.CreateTcp(runtime, config, unlimitedListener);
                limited.Enable();
                unlimited.Enable();

                await limitedListener.Reached.Task.WaitAsync(Limit);
                await Task.Delay(TimeSpan.FromSeconds(1));
                Assert.IsFalse(unlimitedListener.Reached.Task.IsCompleted);

                // also keeps them from being collected, and so stopped, before the check
                limited.Shutdown();
                unlimited.Shutdown();
                runtime.Shutdown();
            }
            finally
            {
                fillers.ForEach(socket => socket.Dispose());
            }
        }

        /// <summary>Connect to an endpoint that accepts nothing until an attempt gets no answer</summary>
        private static async Task FillBacklog(EndPoint endpoint, List<Socket> fillers)
        {
            for (var i = 0; i < 16; ++i)
            {
                var socket = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
                fillers.Add(socket);
                var attempt = socket.ConnectAsync(endpoint);
                if (await Task.WhenAny(attempt, Task.Delay(500)) != attempt)
                {
                    return;
                }
                await attempt;
            }
            Assert.Fail("the backlog never filled");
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
