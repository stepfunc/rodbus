// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! Coarse performance test for Rodbus

use std::net::{Ipv4Addr, SocketAddr};
use std::num::{NonZeroU64, NonZeroUsize};
use std::time::{Duration, Instant};

use rodbus::client::*;
use rodbus::constants::limits::MAX_READ_REGISTERS_COUNT;
use rodbus::server::*;
use rodbus::RequestError;
use rodbus::*;

use clap::Parser;
use tokio::sync::watch;
use tokio::task::JoinSet;

struct Handler;

impl RequestHandler for Handler {
    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        // value is always the address
        Ok(address)
    }
}

/// Listener that signals when the client reaches the Connected state
struct ConnectListener {
    tx: watch::Sender<ClientState>,
}

impl Listener<ClientState> for ConnectListener {
    fn update(&mut self, value: ClientState) -> MaybeAsync<()> {
        let _ = self.tx.send(value);
        MaybeAsync::ready(())
    }
}

#[derive(Parser)]
#[clap(author, version, about, long_about = None)]
struct Cli {
    /// how many connections make requests in parallel
    #[clap(short, long, default_value_t = NonZeroUsize::MIN)]
    sessions: NonZeroUsize,
    /// how many tasks make requests on each connection, each waiting for its response before the next
    #[clap(short, long, default_value_t = NonZeroUsize::MIN)]
    tasks: NonZeroUsize,
    /// how many registers each request reads
    #[clap(short, long, default_value_t = MAX_READ_REGISTERS_COUNT)]
    registers: u16,
    /// how many times to measure: the median tells more than one run
    #[clap(short = 'n', long, default_value_t = NonZeroUsize::MIN)]
    runs: NonZeroUsize,
    /// how long each run lasts
    #[clap(short = 'c', long, default_value = "5")]
    seconds: NonZeroU64,
    #[clap(short, long)]
    log: bool,
    #[clap(short, long, default_value_t = 40000)]
    port: u16,
}

/// Read `range` over and over until `end`, and return how often
async fn make_requests(
    channel: Channel,
    range: AddressRange,
    end: Instant,
) -> Result<u64, RequestError> {
    let params = RequestParam::new(UnitId::new(1), Period::from_secs(1));
    let mut requests = 0;
    while Instant::now() < end {
        channel.read_holding_registers(params, range).await?;
        requests += 1;
    }
    Ok(requests)
}

/// Make requests with `tasks` tasks on each channel, and return how many completed, and how many per second
async fn measure(
    channels: &[Channel],
    tasks: NonZeroUsize,
    range: AddressRange,
    duration: Duration,
) -> Result<(u64, f64), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let mut running = JoinSet::new();
    for channel in channels {
        for _ in 0..tasks.get() {
            running.spawn(make_requests(channel.clone(), range, start + duration));
        }
    }
    let mut requests = 0;
    while let Some(result) = running.join_next().await {
        requests += result??;
    }
    Ok((requests, requests as f64 / start.elapsed().as_secs_f64()))
}

/// How long to wait for a client to connect
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Connect a client to `addr`
async fn connect(
    addr: SocketAddr,
    tasks: NonZeroUsize,
) -> Result<Channel, Box<dyn std::error::Error>> {
    let (tx, mut rx) = watch::channel(ClientState::Disabled);
    let (channel, task) = TcpClient::new(addr.into())
        // each task has at most one request queued, so none is refused or waits for room
        .max_queued_requests(tasks)
        .listener(Box::new(ConnectListener { tx }))
        .task();
    tokio::spawn(task.run());
    channel.enable();
    let connected = rx.wait_for(|state| *state == ClientState::Connected);
    tokio::time::timeout(CONNECT_TIMEOUT, connected).await??;
    Ok(channel)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Cli::parse();
    let range = AddressRange::try_new(0, args.registers)?;

    if args.log {
        // Initialize logging
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_target(false)
            .init();
    }

    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, args.port));
    let handlers = ServerHandlerMap::single(UnitId::new(1), Handler.wrap());
    let (_handle, task) = TcpServer::new(addr)
        .max_sessions(args.sessions)
        .bind(handlers)
        .await?;
    tokio::spawn(task.run());

    let mut channels = Vec::new();
    for _ in 0..args.sessions.get() {
        channels.push(connect(addr, args.tasks).await?);
    }

    println!(
        "{} connections with {} tasks each, reading {} registers per request",
        args.sessions, args.tasks, args.registers
    );
    let duration = Duration::from_secs(args.seconds.get());
    let mut results = Vec::new();
    for run in 1..=args.runs.get() {
        let (requests, requests_per_sec) = measure(&channels, args.tasks, range, duration).await?;
        println!("run {run}: {requests} requests, {requests_per_sec:.0} requests/sec");
        results.push(requests_per_sec);
    }

    results.sort_by(f64::total_cmp);
    // the two in the middle, or the same one twice
    let median = f64::midpoint(results[(results.len() - 1) / 2], results[results.len() / 2]);
    println!("median: {median:.0} requests/sec");

    Ok(())
}
