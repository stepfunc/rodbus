// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! What the builders of a set refuse, and runs of a set on the client core, over its harness. What
//! a set holds and what its values give are checked against a model, without a session

use ::core::num::NonZeroUsize;

use super::*;
use crate::app::error::{AduParseError, InvalidRange, RequestError, RequestErrorDetail};
use crate::app::exception::ExceptionCode;
use crate::app::period::Period;
use crate::app::types::{AddressRange, Indexed, UnitId};
use crate::client::harness::{Harness, Reads, TIMEOUT, read, tcp_client};
use crate::client::{Client, Recorded, Request, Results, RunEvent, TcpSessionOptions};
use crate::test_support::{READ_REGISTER, mbap, register_value};

type Runs = Results<RunEvent>;

/// A run of `set` on unit 1, whose responses and result go to `runs`
fn run(runs: &Runs, set: &ReadSet) -> Request<Recorded> {
    Request::read_set(
        UnitId::new(1),
        Period::saturating(TIMEOUT),
        set,
        runs.sink(),
    )
}

/// A set of three requests, and a run of it that is at its second: the first was answered, and
/// the second written as transaction 1
fn at_the_second_of_three_requests(runs: &Runs) -> Harness {
    let set = ReadSet::builder()
        .holding_registers(0x10, 1)
        .and_then(|x| x.coils(0, 3))
        .and_then(|x| x.input_registers(5, 1))
        .and_then(ReadSetBuilder::build)
        .unwrap();
    let mut harness = Harness::new(tcp_client());
    harness.send(run(runs, &set));
    assert_eq!(harness.take_written(), mbap(0, 1, &READ_REGISTER));
    harness.receive(&mbap(0, 1, &register_value(0x1111)));
    assert_eq!(runs.take(), [register(0x10, 0x1111)]);
    assert_eq!(harness.take_written(), mbap(1, 1, &[1, 0, 0, 0, 3]));
    harness
}

/// What a run gives its sink for a response with the coils `values`, each with its address
fn coils(values: &[(u16, bool)]) -> Result<RunEvent, RequestError> {
    let values = values.iter().map(|x| ReadSetValue::Coil((*x).into()));
    Ok(RunEvent::Response(values.collect()))
}

/// What a run gives its sink for a response with one holding register
fn register(address: u16, value: u16) -> Result<RunEvent, RequestError> {
    let value = ReadSetValue::HoldingRegister(Indexed::new(address, value));
    Ok(RunEvent::Response(vec![value]))
}

/// The results among what the runs gave their sinks since the last call
fn completions(runs: &Runs) -> Vec<Result<RunEvent, RequestError>> {
    let mut events = runs.take();
    events.retain(|event| !matches!(event, Ok(RunEvent::Response(_))));
    events
}

#[test]
fn a_set_needs_a_read() {
    assert_eq!(
        ReadSet::builder().build().unwrap_err(),
        InvalidReadSet::Empty
    );
    let planner = ReadSet::planner(ReadPlanOptions::default());
    assert_eq!(planner.build().unwrap_err(), InvalidReadSet::Empty);
}

#[test]
fn a_builder_refuses_a_range_that_one_request_cannot_read() {
    let builder = ReadSet::builder;
    let too_large = |count, limit| InvalidRange::CountTooLargeForType(count, limit).into();
    builder().coils(0, 2000).unwrap();
    assert_eq!(builder().coils(0, 2001).unwrap_err(), too_large(2001, 2000));
    assert_eq!(
        builder().discrete_inputs(0, 2001).unwrap_err(),
        too_large(2001, 2000)
    );
    builder().holding_registers(0, 125).unwrap();
    assert_eq!(
        builder().holding_registers(0, 126).unwrap_err(),
        too_large(126, 125)
    );
    assert_eq!(
        builder().input_registers(0, 126).unwrap_err(),
        too_large(126, 125)
    );
    assert_eq!(
        builder().coils(0, 0).unwrap_err(),
        InvalidRange::CountOfZero.into()
    );
    assert_eq!(
        builder().coils(0xFFFF, 2).unwrap_err(),
        InvalidRange::AddressOverflow(0xFFFF, 2).into()
    );
}

#[test]
fn a_builder_refuses_ranges_of_one_table_that_overlap() {
    let range = |start, count| AddressRange::try_new(start, count).unwrap();
    // it touches the first, and shares its addresses with one of another table
    let builder = ReadSet::builder()
        .holding_registers(10, 5)
        .and_then(|x| x.holding_registers(15, 5))
        .and_then(|x| x.input_registers(10, 5))
        .unwrap();
    assert_eq!(
        builder.clone().holding_registers(8, 3).unwrap_err(),
        InvalidReadSet::Overlap(range(10, 5), range(8, 3))
    );
    assert_eq!(
        builder.holding_registers(19, 1).unwrap_err(),
        InvalidReadSet::Overlap(range(15, 5), range(19, 1))
    );
}

#[test]
fn a_planner_reads_nothing_more_by_default_and_never_more_than_the_protocol_allows() {
    let set = ReadSet::planner(ReadPlanOptions::default())
        .discrete_inputs(0, 2000)
        // one address apart
        .and_then(|x| x.coils(0, 1))
        .and_then(|x| x.coils(2, 1))
        .and_then(|x| x.input_registers(0, 1))
        .and_then(|x| x.input_registers(2, 1))
        // together one too many
        .and_then(|x| x.holding_registers(0, 125))
        .and_then(|x| x.holding_registers(125, 1))
        .and_then(ReadSetPlanner::build)
        .unwrap();
    assert_eq!(set.requests().count(), 7);

    let options = ReadPlanOptions::default()
        .max_bits(u16::MAX)
        .max_registers(u16::MAX);
    let planner = ReadSet::planner(options);
    assert_eq!(
        planner.clone().coils(0, 2001).unwrap_err(),
        InvalidRange::CountTooLargeForType(2001, 2000).into()
    );
    assert_eq!(
        planner.holding_registers(0, 126).unwrap_err(),
        InvalidRange::CountTooLargeForType(126, 125).into()
    );
}

#[test]
fn a_run_sends_each_request_after_the_answer_to_the_one_before_and_completes_with_what_was_added() {
    // three requests, the last for the registers 7 to 10, of which 8 wasn't added
    let options = ReadPlanOptions::default().register_gap(1);
    let set = ReadSet::planner(options)
        .coils(9, 2)
        .and_then(|x| x.input_registers(9, 2))
        .and_then(|x| x.input_registers(7, 1))
        .and_then(|x| x.discrete_inputs(5, 1))
        .and_then(ReadSetPlanner::build)
        .unwrap();
    let runs = Runs::new();
    let mut harness = Harness::new(tcp_client());
    harness.send(run(&runs, &set));

    assert_eq!(harness.take_written(), mbap(0, 1, &[1, 0, 9, 0, 2]));
    harness.receive(&mbap(0, 1, &[1, 1, 0b10]));
    assert_eq!(runs.take(), [coils(&[(9, false), (10, true)])]);
    // a request made during a run waits for all of it
    let reads = Reads::new();
    harness.send(read(&reads, 2));
    assert_eq!(harness.take_written(), mbap(1, 1, &[2, 0, 5, 0, 1]));
    harness.receive(&mbap(1, 1, &[2, 1, 1]));
    let input = ReadSetValue::DiscreteInput(Indexed::new(5, true));
    assert_eq!(runs.take(), [Ok(RunEvent::Response(vec![input]))]);
    assert_eq!(harness.take_written(), mbap(2, 1, &[4, 0, 7, 0, 4]));
    harness.receive(&mbap(2, 1, &[4, 8, 0, 7, 0, 8, 0, 9, 0, 10]));
    assert_eq!(harness.take_written(), mbap(3, 2, &READ_REGISTER));

    let registers = [7, 9, 10].map(|x| ReadSetValue::InputRegister(Indexed::new(x, x)));
    let registers = RunEvent::Response(registers.to_vec());
    assert_eq!(runs.take(), [Ok(registers), Ok(RunEvent::Done)]);
}

#[test]
fn an_exception_or_a_bad_response_fails_the_run_and_its_other_requests_are_not_sent() {
    let exception = RequestErrorDetail::Exception(ExceptionCode::IllegalDataAddress).into();
    // three coils take one byte, and two follow: it isn't lent to the sink
    let bad_count = AduParseError::TrailingBytes(1);
    for (answer, error) in [
        (&[0x81, 0x02][..], exception),
        (
            &[0x01, 0x02, 0x00, 0x00][..],
            RequestErrorDetail::BadResponse(bad_count).into(),
        ),
    ] {
        let (runs, reads) = (Runs::new(), Reads::new());
        let mut harness = at_the_second_of_three_requests(&runs);
        harness.send(read(&reads, 2));
        harness.receive(&mbap(1, 1, answer));
        assert_eq!(runs.take(), [Err(error)]);
        assert_eq!(harness.take_written(), mbap(2, 2, &READ_REGISTER));
    }

    // two registers where one was asked for
    let runs = Runs::new();
    let set = ReadSet::builder().holding_registers(0x10, 1);
    let mut harness = Harness::new(tcp_client());
    harness.send(run(&runs, &set.and_then(ReadSetBuilder::build).unwrap()));
    harness.receive(&mbap(0, 1, &[0x03, 0x04, 0x00, 0x01, 0x00, 0x02]));
    let error = RequestErrorDetail::BadResponse(AduParseError::TrailingBytes(2));
    assert_eq!(runs.take(), [Err(error.into())]);
}

#[test]
fn a_run_that_nothing_waits_for_sends_no_more_requests() {
    let (runs, reads) = (Runs::new(), Reads::new());
    let mut harness = at_the_second_of_three_requests(&runs);
    // another run, which is abandoned before its turn comes
    let set = ReadSet::builder().coils(0, 3).and_then(|x| x.build());
    harness.send(run(&runs, &set.unwrap()));
    harness.send(read(&reads, 2));
    runs.abandon();
    harness.receive(&mbap(1, 1, &[0x01, 0x01, 0b101]));
    assert_eq!(harness.take_written(), mbap(2, 2, &READ_REGISTER));
    assert_eq!(completions(&runs), []);
}

/// A client that lets a run have `window` requests in flight, and gives up after `max_timeouts`
fn windowed(window: usize, max_timeouts: Option<NonZeroUsize>) -> Harness {
    Harness::new(Client::tcp(TcpSessionOptions {
        max_response_timeouts: max_timeouts,
        max_in_flight: NonZeroUsize::new(window).unwrap(),
    }))
}

// catches a window without a limit, or with another than documented
#[test]
fn a_run_has_at_most_128_requests_in_flight() {
    let builder = ReadSet::builder();
    let set = (0..130)
        .try_fold(builder, |set, address| set.coils(address, 1))
        .and_then(ReadSetBuilder::build)
        .unwrap();
    let one = mbap(0, 1, &[1, 0, 0, 0, 1]).len();
    for window in [129, usize::MAX] {
        let mut harness = windowed(window, None);
        harness.send(run(&Runs::new(), &set));
        assert_eq!(harness.take_written().len(), one.saturating_mul(128));
    }
}
