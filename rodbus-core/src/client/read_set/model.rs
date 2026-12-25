// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

//! The values of a read set against one map for each table, which holds what was added, and the
//! requests the planner chooses against every choice there is

use alloc::collections::{BTreeMap, BTreeSet};

use core::ops::Range;

use proptest::prelude::*;
use scursor::ReadCursor;

use super::set::ReadTable::{self, *};
use super::*;
use crate::app::types::strategies::{packed_bits, packed_registers};
use crate::app::types::{AddressRange, Indexed};
use crate::decode::AppDecodeLevel;

const TABLES: [ReadTable; 4] = [Coils, DiscreteInputs, HoldingRegisters, InputRegisters];

fn index(table: ReadTable) -> usize {
    TABLES.iter().position(|x| *x == table).unwrap()
}

/// What the device holds at `address`, different for each table: any register, or 0 or 1
fn held(table: ReadTable, address: u16) -> u16 {
    let mixed = (table.key(address) | 0x10_0000).wrapping_mul(0x9E37_79B1);
    let value = u16::try_from(mixed >> 16).unwrap();
    if table.is_bits() {
        value % 2
    } else {
        value
    }
}

/// Calls the method of either builder that adds to `$table`
macro_rules! add {
    ($builder:expr, $table:expr, $start:expr, $count:expr) => {
        match $table {
            Coils => $builder.coils($start, $count),
            DiscreteInputs => $builder.discrete_inputs($start, $count),
            HoldingRegisters => $builder.holding_registers($start, $count),
            InputRegisters => $builder.input_registers($start, $count),
        }
    };
}

/// The set that a planner makes of `reads` with `gap`
fn plan(gap: u16, reads: &[(ReadTable, AddressRange)]) -> ReadSet {
    let options = ReadPlanOptions::default().bit_gap(gap).register_gap(gap);
    let add = |set: ReadSetPlanner, (table, range): &(ReadTable, AddressRange)| {
        add!(set, table, range.start(), range.count()).unwrap()
    };
    let planner = reads.iter().fold(ReadSet::planner(options), add);
    planner.build().unwrap()
}

/// `value` at `address` of `table`, as a response gives it
fn item(table: ReadTable, address: u16, value: u16) -> ReadSetValue {
    match table {
        Coils => ReadSetValue::Coil(Indexed::new(address, value == 1)),
        DiscreteInputs => ReadSetValue::DiscreteInput(Indexed::new(address, value == 1)),
        HoldingRegisters => ReadSetValue::HoldingRegister(Indexed::new(address, value)),
        InputRegisters => ReadSetValue::InputRegister(Indexed::new(address, value)),
    }
}

/// Answer every request of `set` from the device: the values stored, and those each response gives
///
/// The storage is reused: a run in which every bit is 1 went before.
fn run(set: &ReadSet) -> (ReadSetValues, Vec<Vec<ReadSetValue>>) {
    let mut values = ReadSetValues::new(set);
    let mut given = vec![];
    for (table, range) in set.requests() {
        let held: Vec<u16> = range.iter().map(|x| held(table, x)).collect();
        let bytes = if table.is_bits() {
            packed_bits(&held.iter().map(|x| *x == 1).collect::<Vec<_>>())
        } else {
            packed_registers(&held)
        };
        let mut answer = |bytes: &[u8]| {
            let count = u8::try_from(bytes.len()).unwrap();
            let block = [&[count], bytes].concat();
            let mut cursor = ReadCursor::new(&block);
            let (request, level) = (Block { table, range }, AppDecodeLevel::Nothing);
            let response = ReadSetResponse::parse(set, request, &mut cursor, level).unwrap();
            values.update(response);
            response.iter().collect()
        };
        answer(&vec![0xFF; bytes.len()]);
        given.push(answer(&bytes));
    }
    (values, given)
}

/// Check that `values` gives what `maps` hold of each table at each address, and several registers only
/// where each address after the first is in `joined`, with the one before it
fn check_values(values: &ReadSetValues, maps: &[BTreeMap<u16, u16>; 4], joined: &BTreeSet<u32>) {
    for address in (0..=100).chain(65_440..=u16::MAX) {
        let one = |table: ReadTable| maps[index(table)].get(&address).copied();
        assert_eq!(values.coil(address).map(u16::from), one(Coils));
        assert_eq!(
            values.discrete_input(address).map(u16::from),
            one(DiscreteInputs)
        );
        assert_eq!(values.holding_register(address), one(HoldingRegisters));
        assert_eq!(values.input_register(address), one(InputRegisters));
        check_several::<2>(values, maps, joined, address);
        check_several::<3>(values, maps, joined, address);
        check_several::<8>(values, maps, joined, address);
    }
}

fn check_several<const N: usize>(
    values: &ReadSetValues,
    maps: &[BTreeMap<u16, u16>; 4],
    joined: &BTreeSet<u32>,
    address: u16,
) {
    let several = |table: ReadTable| -> Option<[u16; N]> {
        let addresses = (address..=u16::MAX).take(N);
        let together = addresses
            .clone()
            .skip(1)
            .all(|x| joined.contains(&table.key(x)));
        let held = addresses.map_while(|x| maps[index(table)].get(&x).copied());
        let held: Vec<_> = held.collect();
        together.then(|| held.try_into().ok())?
    };
    assert_eq!(
        values.holding_registers::<N>(address),
        several(HoldingRegisters)
    );
    assert_eq!(
        values.input_registers::<N>(address),
        several(InputRegisters)
    );
}

/// The keys of `count` addresses of `table` from `start`
fn keys(table: ReadTable, start: u16, count: u16) -> Range<u32> {
    let first = table.key(start);
    first..first.saturating_add(count.into())
}

/// The groups that `added` make, where each address in `joined` belongs with the one before it
fn groups(added: &BTreeSet<u32>, joined: &BTreeSet<u32>) -> Vec<Range<u32>> {
    let mut groups: Vec<Range<u32>> = vec![];
    for key in added {
        let end = key.saturating_add(1);
        if joined.contains(key) {
            groups.last_mut().unwrap().end = end;
        } else {
            groups.push(*key..end);
        }
    }
    groups
}

/// Every way to read each of `groups` whole and once, in requests within the largest count and gap
/// that `options` gives for the table of an address
fn plans<F>(groups: &[Range<u32>], options: F) -> Vec<Vec<Range<u32>>>
where
    F: Fn(u32) -> (u16, u16),
{
    // each number says, a bit for each group after the first, whether it starts a request
    let choices = 0..1u32 << groups[1..].len();
    let plan = |choice: u32| {
        let mut requests = vec![groups[0].clone()];
        for (i, group) in groups[1..].iter().enumerate() {
            let last = requests.last_mut().unwrap();
            if choice & (1 << i) != 0 {
                requests.push(group.clone());
            } else if last.start >> 16 == group.start >> 16
                && group.start.abs_diff(last.end) <= options(last.start).1.into()
            {
                last.end = group.end;
            } else {
                return None;
            }
        }
        let allowed = |x: &Range<u32>| x.end.abs_diff(x.start) <= options(x.start).0.into();
        requests.iter().all(allowed).then_some(requests)
    };
    choices.filter_map(plan).collect()
}

// catches a count or a gap that is cut to eight bits, in either walk
#[test]
fn a_long_group_and_a_long_gap_are_walked_whole() {
    // the most coils that one request reads
    let set = ReadSet::planner(ReadPlanOptions::default().bit_gap(2000))
        .coils(63_536, 256)
        .and_then(|x| x.coils(65_534, 2))
        .and_then(ReadSetPlanner::build)
        .unwrap();
    let (values, given) = run(&set);
    let addresses: Vec<u16> = (63_536..63_792).chain([65_534, 65_535]).collect();
    let expected = addresses.iter().map(|x| item(Coils, *x, held(Coils, *x)));
    assert_eq!(given, [expected.collect::<Vec<_>>()]);
    for address in addresses {
        assert_eq!(
            values.coil(address).map(u16::from),
            Some(held(Coils, address))
        );
    }
}

proptest! {
    // Catches a value from the wrong place, table or group, one kept or given for an address that a
    // request only read to reach the next, and a lookup of several across groups that weren't joined
    #[test]
    fn a_set_gives_the_values_that_were_added_and_no_others(
        gap in prop::option::of(0..=20u16),
        adds in prop::collection::vec(
            (prop::sample::select(&TABLES), prop_oneof![0..60u16, 65_470..=65_527u16], 1..=9u16),
            1..20,
        ),
    ) {
        let mut maps: [BTreeMap<u16, u16>; 4] = Default::default();
        // the addresses that an add joins to the one before them
        let mut joined = BTreeSet::new();
        let mut accepted = vec![];
        let mut builder = ReadSet::builder();
        for (table, start, count) in adds {
            let addresses = (start..=u16::MAX).take(count.into());
            let read = (table, AddressRange::try_new(start, count).unwrap());
            let map = &mut maps[index(table)];
            if gap.is_none() {
                let overlaps = addresses.clone().any(|x| map.contains_key(&x));
                match add!(builder.clone(), table, start, count) {
                    Ok(next) => builder = next,
                    Err(InvalidReadSet::Overlap(earlier, new)) => {
                        prop_assert!(overlaps && accepted.contains(&(table, earlier)));
                        prop_assert!(earlier.iter().any(|x| addresses.clone().any(|y| x == y)));
                        prop_assert_eq!(new, read.1);
                        continue;
                    }
                    Err(err) => panic!("{err}"),
                }
                prop_assert!(!overlaps);
            }
            map.extend(addresses.clone().map(|x| (x, held(table, x))));
            joined.extend(addresses.skip(1).map(|x| table.key(x)));
            accepted.push(read);
        }

        let set = match gap {
            Some(gap) => plan(gap, &accepted),
            None => {
                let set = builder.build().unwrap();
                // each add is a request, in that order
                prop_assert!(set.requests().eq(accepted));
                set
            }
        };
        // there is no room for values that weren't added
        prop_assert_eq!(set.size(), maps.iter().flatten().count());
        let (values, given) = run(&set);
        let expected: Vec<Vec<_>> = set
            .requests()
            .map(|(table, range)| {
                let map = &maps[index(table)];
                let added = |x| map.get(&x).map(|value| item(table, x, *value));
                range.iter().filter_map(added).collect()
            })
            .collect();
        prop_assert_eq!(given, expected);

        check_values(&values, &maps, &joined);
        let zeros = maps.map(|map| map.into_keys().map(|address| (address, 0)).collect());
        check_values(&ReadSetValues::new(&set), &zeros, &joined);
    }

    // Catches a group split or left out, an address read twice, a request past the largest count
    // or gap, or across two tables, one that reads past what was added, and one more than needed
    #[test]
    fn a_plan_is_one_of_the_shortest_there_are(
        bits in (4..=9u16, 0..=12u16),
        registers in (4..=9u16, 0..=12u16),
        adds in prop::collection::vec(
            (prop::sample::select(&TABLES), prop_oneof![0..12u16, 65_524..=65_532u16], 1..=4u16),
            1..11,
        ),
    ) {
        let options = |key: u32| if key < HoldingRegisters.key(0) { bits } else { registers };
        let mut planner = ReadSet::planner(
            ReadPlanOptions::default()
                .max_bits(bits.0)
                .bit_gap(bits.1)
                .max_registers(registers.0)
                .register_gap(registers.1),
        );
        let (mut added, mut joined) = (BTreeSet::new(), BTreeSet::new());
        for (table, start, count) in adds {
            let new = keys(table, start, count);
            let (mut all, mut all_joined) = (added.clone(), joined.clone());
            all.extend(new.clone());
            all_joined.extend(new.clone().skip(1));
            let group = groups(&all, &all_joined).into_iter().find(|x| x.contains(&new.start));
            let group = group.unwrap();
            let fits = group.end.abs_diff(group.start) <= options(new.start).0.into();

            // refused if what it joins becomes more than one request can read
            let next = add!(planner.clone(), table, start, count);
            prop_assert_eq!(next.is_ok(), fits);
            if let Ok(next) = next {
                (planner, added, joined) = (next, all, all_joined);
            }
        }

        let set = planner.build().unwrap();

        let requests: Vec<_> = set.requests().map(|(t, x)| keys(t, x.start(), x.count())).collect();
        let plans = plans(&groups(&added, &joined), options);
        prop_assert_eq!(Some(requests.len()), plans.iter().map(Vec::len).min());
        prop_assert!(plans.contains(&requests), "{:?}", requests);
    }
}
