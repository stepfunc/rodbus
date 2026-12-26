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
    /// <summary>Configurations, devices, and what happens after a shutdown or when a callback throws</summary>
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
        }

        /// <summary>Allows reads of coils, throws for discrete inputs, and doesn't implement the rest</summary>
        private class PartialAuthorizationHandler : IAuthorizationHandler
        {
            public Authorization ReadCoils(byte unitId, AddressRange range, string role) => Authorization.Allow;
            public Authorization ReadDiscreteInputs(byte unitId, AddressRange range, string role) => throw new InvalidOperationException("on purpose");
        }

        /// <summary>Stores what the client sends, except that a single register gets one more</summary>
        private class StoringWriteHandler : IWriteHandler
        {
            /// <summary>Runs in the write handler of a single coil</summary>
            public Action OnCoil = () => { };

            public WriteResult WriteSingleCoil(ushort index, bool value, Database database)
            {
                OnCoil();
                return WriteResult.Store();
            }

            public WriteResult WriteSingleRegister(ushort index, ushort value, Database database)
            {
                database.UpdateHoldingRegister(index, (ushort)(value + 1));
                return WriteResult.Handled();
            }

            public WriteResult WriteMultipleCoils(ushort start, ICollection<BitValue> it, Database database) => WriteResult.Store();
            public WriteResult WriteMultipleRegisters(ushort start, ICollection<RegisterValue> it, Database database) => WriteResult.Store();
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

        /// <summary>A map with one device, whose first points are true</summary>
        private static (DeviceMap, Device) CreateMap(IWriteHandler handler)
        {
            var map = new DeviceMap();
            var device = map.AddDevice(Unit, handler);
            device.Transaction(db =>
            {
                db.AddCoil(0, true);
                db.AddDiscreteInput(0, true);
            });
            return (map, device);
        }

        private static Server StartServer(Runtime runtime, DeviceMap map) =>
            Server.StartTcp(runtime, new TcpServerConfig(Host, 0), map);

        private static Client CreateClient(Runtime runtime, ushort port, Listener listener) =>
            Client.CreateTcp(runtime, new TcpClientConfig(Host, port), listener);

        /// <summary>A client that is connected to the server, with TLS if it has a configuration for it</summary>
        private static async Task<Client> Connect(Runtime runtime, Server server, Listener listener = null, TlsClientConfig tlsConfig = null)
        {
            listener ??= new Listener();
            var config = new TcpClientConfig(Host, server.GetLocalPort());
            var client = tlsConfig == null ? Client.CreateTcp(runtime, config, listener) : Client.CreateTls(runtime, config, tlsConfig, listener);
            client.Enable();
            await listener.Connected;
            return client;
        }

        private static async Task<bool> ReadCoil(Client client, ushort index) =>
            (await client.ReadCoils(Param, new AddressRange(index, 1)).WaitAsync(Limit)).Single().Value;

        private static async Task<ushort> ReadRegister(Client client, ushort index) =>
            (await client.ReadHoldingRegisters(Param, new AddressRange(index, 1)).WaitAsync(Limit)).Single().Value;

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
            var (map, _) = CreateMap(new ThrowingWriteHandler());
            var server = StartServer(runtime, map);
            var listener = new Listener();
            var client = await Connect(runtime, server, listener);

            await AssertFails(client.WriteSingleCoil(Param, new BitValue(0, false)), RequestError.ModbusExceptionServerDeviceFailure);
            // the server goes on
            Assert.IsTrue(await ReadCoil(client, 0));

            server.Shutdown();
            await listener.Disconnected;
            client.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>
        /// Catches a device or a server that keeps the write handler: in an application, that handler may refer to
        /// them, and none would ever be collected
        /// </summary>
        [DataTestMethod, Timeout(60_000)]
        [DataRow(false)]
        [DataRow(true)]
        public void AStoppedServerReleasesItsHandler(bool stopRuntime)
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (handler, device, server) = StartWithCollectableHandler(runtime);
            if (stopRuntime)
            {
                runtime.Shutdown();
            }
            else
            {
                server.Shutdown();
            }
            while (handler.IsAlive)
            {
                GC.Collect();
                GC.WaitForPendingFinalizers();
                Thread.Sleep(10);
            }
            // both were held all along, and still work
            device.Transaction(db => { });
            server.Shutdown();
            runtime.Shutdown();
        }

        [MethodImpl(MethodImplOptions.NoInlining)]
        private static (WeakReference, Device, Server) StartWithCollectableHandler(Runtime runtime)
        {
            var handler = new StoringWriteHandler();
            var (map, device) = CreateMap(handler);
            return (new WeakReference(handler), device, StartServer(runtime, map));
        }

        [TestMethod, Timeout(60_000)]
        public async Task AnAuthorizationThatThrowsOrIsntWrittenDeniesTheRequest()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, _) = CreateMap(new ThrowingWriteHandler());
            var server = Server.StartTlsWithAuthorization(runtime, new TcpServerConfig(Host, 0),
                TlsServerConfig.TrustCa(Cert("ca_chain", "ca_cert.pem"), CaIdentity("server"), MinTlsVersion.V12),
                map, new PartialAuthorizationHandler());
            var tlsConfig = TlsClientConfig.TrustCa("test.com", Cert("ca_chain", "ca_cert.pem"), CaIdentity("client"), MinTlsVersion.V12);
            var client = await Connect(runtime, server, tlsConfig: tlsConfig);

            await AssertFails(client.ReadDiscreteInputs(Param, First), RequestError.ModbusExceptionIllegalFunction);
            // an authorized one fails with an illegal data address, since there are no registers
            await AssertFails(client.ReadHoldingRegisters(Param, First), RequestError.ModbusExceptionIllegalFunction);
            Assert.IsTrue(await ReadCoil(client, 0));

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>Refuses a coil with a standard exception, and a register with its value as the exception code</summary>
        private class RefusingWriteHandler : IWriteHandler
        {
            public WriteResult WriteSingleCoil(ushort index, bool value, Database database) => WriteResult.Reject(ModbusException.IllegalDataValue);
            public WriteResult WriteSingleRegister(ushort index, ushort value, Database database) => WriteResult.RejectRaw((byte)value);
        }

        [TestMethod, Timeout(60_000)]
        public async Task AWriteHandlerCanRefuseAWrite()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, _) = CreateMap(new RefusingWriteHandler());
            var server = StartServer(runtime, map);
            var client = await Connect(runtime, server);

            await AssertFails(client.WriteSingleCoil(Param, new BitValue(0, false)), RequestError.ModbusExceptionIllegalDataValue);
            Assert.IsTrue(await ReadCoil(client, 0));
            // a code outside the standard, and one that has a name, which shows that the code arrives
            await AssertFails(client.WriteSingleRegister(Param, new RegisterValue(0, 0x80)), RequestError.ModbusExceptionUnknown);
            await AssertFails(client.WriteSingleRegister(Param, new RegisterValue(0, 0x06)), RequestError.ModbusExceptionServerDeviceBusy);

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        private class EmptyWriteHandler : IWriteHandler
        {
        }

        [TestMethod, Timeout(60_000)]
        public async Task AWriteCallbackThatIsntWrittenRefusesTheWrite()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, _) = CreateMap(new EmptyWriteHandler());
            var server = StartServer(runtime, map);
            var client = await Connect(runtime, server);

            await AssertFails(client.WriteSingleCoil(Param, new BitValue(0, false)), RequestError.ModbusExceptionIllegalFunction);
            Assert.IsTrue(await ReadCoil(client, 0));

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public void AClientAndAServerCanBeUsedAfterTheirShutdown()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, _) = CreateMap(new ThrowingWriteHandler());
            var server = StartServer(runtime, map);
            var port = server.GetLocalPort();
            var client = CreateClient(runtime, port, new Listener());

            client.Shutdown();
            client.Shutdown();
            client.Enable();
            client.Disable();
            client.SetDecodeLevel(DecodeLevel.Nothing());
            AssertRefused(ParamError.Shutdown, () => client.ReadCoils(Param, First));

            server.Shutdown();
            server.Shutdown();
            server.SetDecodeLevel(DecodeLevel.Nothing());
            Assert.AreEqual(port, server.GetLocalPort());
            runtime.Shutdown();
        }

        [TestMethod, Timeout(60_000)]
        public void AStoppedRuntimeRefusesNewObjectsAndStopsExistingOnes()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var client = CreateClient(runtime, 50033, new Listener());
            var (usedMap, device) = CreateMap(new ThrowingWriteHandler());
            var stopped = StartServer(runtime, usedMap);
            runtime.Shutdown();
            runtime.Shutdown();

            AssertRefused(ParamError.Shutdown, () => client.ReadCoils(Param, First));
            client.Enable();
            client.Shutdown();
            var coil = false;
            device.Transaction(db => coil = db.GetCoil(0));
            Assert.IsTrue(coil);
            stopped.Shutdown();
            AssertRefused(ParamError.RuntimeDestroyed, () => CreateClient(runtime, 50033, new Listener()));

            // the refused start left the map as it was
            var (map, _) = CreateMap(new ThrowingWriteHandler());
            AssertRefused(ParamError.RuntimeDestroyed, () => StartServer(runtime, map));
            var other = new Runtime(new RuntimeConfig());
            StartServer(other, map).Shutdown();
            other.Shutdown();
        }

        /// <summary>Catches a start that takes the map before it binds, and a refusal that changes the map</summary>
        [TestMethod, Timeout(60_000)]
        public async Task AMapServesAfterAFailedStartAndOnlyOnce()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, _) = CreateMap(new StoringWriteHandler());
            AssertRefused(ParamError.DuplicateUnitId, () => map.AddDevice(Unit, new ThrowingWriteHandler()));
            using var taken = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
            taken.Bind(new IPEndPoint(IPAddress.Loopback, 0));
            taken.Listen(1);
            var takenPort = (ushort)((IPEndPoint)taken.LocalEndPoint).Port;
            AssertRefused(ParamError.ServerBindError, () => Server.StartTcp(runtime, new TcpServerConfig(Host, takenPort), map));

            var server = StartServer(runtime, map);
            AssertRefused(ParamError.Consumed, () => map.AddDevice(2, new ThrowingWriteHandler()));
            AssertRefused(ParamError.Consumed, () => StartServer(runtime, map));

            var client = await Connect(runtime, server);
            await client.WriteSingleCoil(Param, new BitValue(0, false)).WaitAsync(Limit);
            Assert.IsFalse(await ReadCoil(client, 0));

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>
        /// Catches a maximum that is swapped with the one of handshakes, a zero that leaves the default, and a server
        /// that uses its configuration up
        /// </summary>
        [TestMethod, Timeout(60_000)]
        public async Task AServerConfigCanBeChangedAndUsedAgain()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var config = new TcpServerConfig(Host, 0);
            config.SetMaxSessions(0);
            var single = Server.StartTcp(runtime, config, CreateMap(new ThrowingWriteHandler()).Item1);
            config.SetMaxSessions(2);
            var pair = Server.StartTcp(runtime, config, CreateMap(new ThrowingWriteHandler()).Item1);

            await AssertHolds(1, single.GetLocalPort());
            await AssertHolds(2, pair.GetLocalPort());

            single.Shutdown();
            pair.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>One more session than the server holds closes the oldest one, and only that</summary>
        private static async Task AssertHolds(int sessions, ushort port)
        {
            var connections = new List<(Socket, Task<int>)>();
            try
            {
                for (var i = 0; i < sessions + 1; ++i)
                {
                    connections.Add(await Open(port));
                }
                var (_, oldest) = connections[0];
                Assert.AreEqual(0, await oldest.WaitAsync(Limit));
                // a session that would be closed too is the next oldest, before the new one
                await Task.Delay(100);
                Assert.IsTrue(connections.Skip(1).All(x => !x.Item2.IsCompleted));
            }
            finally
            {
                connections.ForEach(x => x.Item1.Dispose());
            }
        }

        /// <summary>A connection that sends nothing, and the read that ends when the server closes it</summary>
        private static async Task<(Socket, Task<int>)> Open(ushort port)
        {
            var socket = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
            await socket.ConnectAsync(IPAddress.Loopback, port).WaitAsync(Limit);
            return (socket, ReadToEnd(socket));
        }

        private static async Task<int> ReadToEnd(Socket socket)
        {
            try
            {
                return await socket.ReceiveAsync(new byte[1], SocketFlags.None);
            }
            catch (SocketException ex) when (ex.SocketErrorCode == SocketError.ConnectionReset)
            {
                return 0;
            }
        }

        /// <summary>
        /// Catches a maximum that isn't applied or a zero that leaves the default. A handshake that stalls holds its
        /// place for 5 seconds, so without the maximum the first connection closes before the last.
        /// </summary>
        [DataTestMethod, Timeout(60_000)]
        [DataRow(0, 1)]
        [DataRow(2, 2)]
        public async Task ATlsServerLimitsItsHandshakes(int max, int held)
        {
            var runtime = new Runtime(new RuntimeConfig());
            var config = new TcpServerConfig(Host, 0);
            config.SetMaxHandshakes((ushort)max);
            var server = Server.StartTls(runtime, config,
                TlsServerConfig.TrustCa(Cert("ca_chain", "ca_cert.pem"), CaIdentity("server"), MinTlsVersion.V12),
                CreateMap(new ThrowingWriteHandler()).Item1);

            var stalled = new List<(Socket, Task<int>)>();
            for (var i = 0; i < held; ++i)
            {
                stalled.Add(await Open(server.GetLocalPort()));
            }
            var (refused, closed) = await Open(server.GetLocalPort());
            Assert.AreEqual(0, await closed.WaitAsync(Limit));
            Assert.IsTrue(stalled.All(x => !x.Item2.IsCompleted));

            refused.Dispose();
            stalled.ForEach(x => x.Item1.Dispose());
            server.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>Catches a filter that isn't applied, or that a server shares instead of copying</summary>
        [TestMethod, Timeout(60_000)]
        public async Task AFilterRefusesOtherAddresses()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var filter = new AddressFilter("192.0.2.1");
            var config = new TcpServerConfig(Host, 0);
            config.SetFilter(filter);
            filter.Add(Host);
            var server = Server.StartTcp(runtime, config, CreateMap(new ThrowingWriteHandler()).Item1);

            var (socket, closed) = await Open(server.GetLocalPort());
            Assert.AreEqual(0, await closed.WaitAsync(Limit));

            socket.Dispose();
            server.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>
        /// Catches a transaction that waits for a lock its own thread holds, a refused one that lets the next through,
        /// and a mark that covers other threads or is left behind
        /// </summary>
        [TestMethod, Timeout(60_000)]
        public async Task ATransactionInsideAnotherIsRefused()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var handler = new StoringWriteHandler();
            var (map, device) = CreateMap(handler);
            var other = map.AddDevice(2, new ThrowingWriteHandler());
            var results = new List<ParamError>();
            void Nest()
            {
                results.Add(Transaction(device));
                results.Add(Transaction(other));
            }
            var refused = new[] { ParamError.NestedTransaction, ParamError.NestedTransaction };

            // checked outside, since the binding catches what a transaction throws
            var elsewhere = ParamError.NestedTransaction;
            device.Transaction(db =>
            {
                Nest();
                // a thread of its own: waiting for a task can run it on this one
                var thread = new Thread(() => elsewhere = Transaction(other));
                thread.Start();
                thread.Join();
            });
            CollectionAssert.AreEqual(refused, results);
            Assert.AreEqual(ParamError.Ok, elsewhere);
            Assert.AreEqual(ParamError.Ok, Transaction(device));

            // an error that the inner call throws doesn't fail the outer one
            device.Transaction(db => other.Transaction(_ => { }));

            results.Clear();
            handler.OnCoil = Nest;
            var server = StartServer(runtime, map);
            var client = await Connect(runtime, server);
            await client.WriteSingleCoil(Param, new BitValue(0, false)).WaitAsync(Limit);
            CollectionAssert.AreEqual(refused, results);
            Assert.AreEqual(ParamError.Ok, Transaction(device));

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        private static ParamError Transaction(Device device)
        {
            try
            {
                device.Transaction(db => { });
                return ParamError.Ok;
            }
            catch (ParamException ex)
            {
                return ex.error;
            }
        }

        /// <summary>
        /// Catches a write that stores part of its values, a store of what is left of the iterator, which the binding
        /// has read to its end, and one that overwrites what the handler set
        /// </summary>
        [TestMethod, Timeout(60_000)]
        public async Task AWriteResultDecidesWhatIsStored()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, device) = CreateMap(new StoringWriteHandler());
            device.Transaction(db =>
            {
                // 0 and 1, then 3: there is no point 2
                db.AddCoil(1, true);
                db.AddCoil(3, true);
                foreach (var i in new ushort[] { 0, 1, 3 })
                {
                    db.AddHoldingRegister(i, 7);
                }
            });
            var server = StartServer(runtime, map);
            var client = await Connect(runtime, server);

            var hole = RequestError.ModbusExceptionIllegalDataAddress;
            await AssertFails(client.WriteMultipleCoils(Param, 1, new[] { false, false, false }), hole);
            await AssertFails(client.WriteMultipleRegisters(Param, 1, new ushort[] { 1, 2, 3 }), hole);
            await AssertFails(client.WriteSingleCoil(Param, new BitValue(2, false)), hole);
            Assert.IsTrue(await ReadCoil(client, 1));
            Assert.IsTrue(await ReadCoil(client, 3));
            Assert.AreEqual(7, await ReadRegister(client, 1));
            Assert.AreEqual(7, await ReadRegister(client, 3));

            await client.WriteMultipleCoils(Param, 0, new[] { true, false }).WaitAsync(Limit);
            Assert.IsTrue(await ReadCoil(client, 0));
            Assert.IsFalse(await ReadCoil(client, 1));
            await client.WriteMultipleRegisters(Param, 0, new ushort[] { 10, 11 }).WaitAsync(Limit);
            Assert.AreEqual(10, await ReadRegister(client, 0));
            Assert.AreEqual(11, await ReadRegister(client, 1));

            await client.WriteSingleRegister(Param, new RegisterValue(0, 20)).WaitAsync(Limit);
            Assert.AreEqual(21, await ReadRegister(client, 0));

            client.Shutdown();
            server.Shutdown();
            runtime.Shutdown();
        }

        /// <summary>Catches a device that serves another database than the one its transactions use</summary>
        [TestMethod, Timeout(60_000)]
        public async Task ADeviceAndItsServerShareTheValues()
        {
            var runtime = new Runtime(new RuntimeConfig());
            var (map, device) = CreateMap(new StoringWriteHandler());
            device.Transaction(db => db.AddHoldingRegister(5, 42));
            var server = StartServer(runtime, map);
            var client = await Connect(runtime, server);
            Assert.AreEqual(42, await ReadRegister(client, 5));

            device.Transaction(db => db.UpdateHoldingRegister(5, 43));
            Assert.AreEqual(43, await ReadRegister(client, 5));

            await client.WriteMultipleRegisters(Param, 5, new ushort[] { 44 }).WaitAsync(Limit);
            Assert.AreEqual(44, GetRegister(device, 5));
            client.Shutdown();
            server.Shutdown();
            Assert.AreEqual(44, GetRegister(device, 5));
            runtime.Shutdown();
            Assert.AreEqual(44, GetRegister(device, 5));
        }

        private static ushort GetRegister(Device device, ushort index)
        {
            ushort value = 0;
            device.Transaction(db => value = db.GetHoldingRegister(index));
            return value;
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
            var tcpConfig = new TcpClientConfig(Host, ClosedPort());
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

        /// <summary>A port that was free a moment ago, so it refuses connections. macOS drops them while a socket is bound to it</summary>
        private static ushort ClosedPort()
        {
            using var socket = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp);
            socket.Bind(new IPEndPoint(IPAddress.Loopback, 0));
            return (ushort)((IPEndPoint)socket.LocalEndPoint).Port;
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
