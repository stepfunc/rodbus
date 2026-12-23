// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The server that `conformance/run.py` tests
//!
//! usage: conformance-server <endpoint>
//!
//! Unit 255 has 3,000 points of each type, from address 0. Their values are computed from the
//! address, differently for each type, whatever was written to them, so the tests know every value.
//!
//! It prints a line once it listens, and logs to stderr.

use anyhow::Context;

use rodbus::server::*;
use rodbus::*;

const UNIT_ID: u8 = 255;
const POINT_COUNT: u16 = 3000;

struct Points;

/// `value` if there is a point at `address`
fn at<T>(address: u16, value: T) -> Result<T, ExceptionCode> {
    if address < POINT_COUNT {
        Ok(value)
    } else {
        Err(ExceptionCode::IllegalDataAddress)
    }
}

/// Whether there is a point at every address of `range`
fn check(range: AddressRange) -> Result<(), ExceptionCode> {
    if range.to_std_range().end <= usize::from(POINT_COUNT) {
        Ok(())
    } else {
        Err(ExceptionCode::IllegalDataAddress)
    }
}

impl RequestHandler for Points {
    fn read_coil(&self, address: u16) -> Result<bool, ExceptionCode> {
        at(address, address.is_multiple_of(3))
    }

    fn read_discrete_input(&self, address: u16) -> Result<bool, ExceptionCode> {
        at(address, address.is_multiple_of(5))
    }

    fn read_holding_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        at(address, address)
    }

    fn read_input_register(&self, address: u16) -> Result<u16, ExceptionCode> {
        at(address, u16::MAX - address)
    }

    fn write_single_coil(&mut self, value: Indexed<bool>) -> Result<(), ExceptionCode> {
        at(value.index, ())
    }

    fn write_single_register(&mut self, value: Indexed<u16>) -> Result<(), ExceptionCode> {
        at(value.index, ())
    }

    fn write_multiple_coils(&mut self, values: WriteCoils) -> Result<(), ExceptionCode> {
        check(values.range)
    }

    fn write_multiple_registers(&mut self, values: WriteRegisters) -> Result<(), ExceptionCode> {
        check(values.range)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();

    let endpoint = std::env::args()
        .nth(1)
        .context("usage: conformance-server <endpoint>")?;
    let map = ServerHandlerMap::single(UnitId::new(UNIT_ID), Points.wrap());
    // the server runs for as long as its handle lives
    let (_server, task) = TcpServer::new(endpoint.parse()?)
        .decode_level(DecodeLevel::new(
            AppDecodeLevel::DataHeaders,
            FrameDecodeLevel::Nothing,
            PhysDecodeLevel::Nothing,
        ))
        .bind(map)
        .await?;
    println!("listening");
    task.run().await;
    Ok(())
}
