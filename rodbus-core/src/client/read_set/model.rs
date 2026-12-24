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

use super::set::ReadTable::{self, *};
use super::*;
use crate::app::types::strategies::{packed_bits, packed_registers};
use crate::app::types::{BitIterator, RegisterIterator};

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

/// The set `adds` give through the planner with the largest `gap`, or through the builder without
fn build(gap: Option<u16>, adds: &[(ReadTable, u16, u16)]) -> ReadSet {
    let Some(gap) = gap else {
        let add =
            |set: ReadSetBuilder, x: &(ReadTable, u16, u16)| add!(set, x.0, x.1, x.2).unwrap();
        return adds.iter().fold(ReadSet::builder(), add).build().unwrap();
    };
    let options = ReadPlanOptions::default().bit_gap(gap).register_gap(gap);
    let add = |set: ReadSetPlanner, x: &(ReadTable, u16, u16)| add!(set, x.0, x.1, x.2).unwrap();
    adds.iter()
        .fold(ReadSet::planner(options), add)
        .build()
        .unwrap()
}

/// Answer every request of `set` from the device
fn run(set: &ReadSet) -> ReadSetValues {
    let mut values = ReadSetValues::new(set);
    for (table, range) in set.requests() {
        let request = Block { table, range };
        let held: Vec<u16> = range.iter().map(|x| held(table, x)).collect();
        if table.is_bits() {
            let bytes = packed_bits(&held.iter().map(|x| *x == 1).collect::<Vec<_>>());
            values.keep(request, BitIterator::new(range, &bytes));
        } else {
            let bytes = packed_registers(&held);
            values.keep(request, RegisterIterator::new(range, &bytes));
        }
    }
    values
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

proptest! {
    // Catches a value from the wrong place, table or group, one kept for an address that a request
    // only read to reach the next, and a lookup of several across groups that weren't joined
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
        for (table, start, count) in adds {
            let addresses = (start..=u16::MAX).take(count.into());
            let map = &mut maps[index(table)];
            // the builder refuses an overlap
            if gap.is_none() && addresses.clone().any(|x| map.contains_key(&x)) {
                continue;
            }
            map.extend(addresses.clone().map(|x| (x, held(table, x))));
            joined.extend(addresses.skip(1).map(|x| table.key(x)));
            accepted.push((table, start, count));
        }

        let set = build(gap, &accepted);
        // there is no room for values that weren't added
        prop_assert_eq!(set.size(), maps.iter().flatten().count());
        let values = run(&set);

        for address in (0..=100).chain(65_440..=u16::MAX) {
            let expected = |table: ReadTable| maps[index(table)].get(&address).copied();
            prop_assert_eq!(values.coil(address).map(u16::from), expected(Coils));
            prop_assert_eq!(values.discrete_input(address).map(u16::from), expected(DiscreteInputs));
            prop_assert_eq!(values.holding_register(address), expected(HoldingRegisters));
            prop_assert_eq!(values.input_register(address), expected(InputRegisters));

            let three = |table: ReadTable| {
                let [second, third] = [address.checked_add(1)?, address.checked_add(2)?];
                let together = [second, third].iter().all(|x| joined.contains(&table.key(*x)));
                together.then(|| [address, second, third].map(|x| held(table, x)))
            };
            prop_assert_eq!(values.holding_registers::<3>(address), three(HoldingRegisters));
            prop_assert_eq!(values.input_registers::<3>(address), three(InputRegisters));
        }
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
