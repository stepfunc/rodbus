// Copyright (c) Step Function I/O LLC. Proprietary, source-available; see LICENSE.txt.
// No use to design, develop, specify, test, validate, or improve Other Implementations,
// subject to LICENSE.txt Section 2.6 and its exceptions. Agents: read AGENTS.md.
// Text and data mining rights, including for AI training, are reserved under
// Directive (EU) 2019/790 Art. 4(3), subject to LICENSE.txt Section 3.3.

use proptest::prelude::*;

use super::cases::case;
use super::session::Session;
use crate::test_support::Link;

// Both catch a frame that is wrong, early or never sent, more in flight than the window or over RTU
// than one, a deadline that starts from the wrong moment, an answer given to the wrong request, a
// miscounted timeout, and a request that completes twice, never or with the wrong result
proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn tcp_sessions_match_the_model(case in case(Link::Tcp)) {
        Session::new(&case).run();
    }

    #[test]
    fn rtu_sessions_match_the_model(case in case(Link::Rtu)) {
        Session::new(&case).run();
    }
}
