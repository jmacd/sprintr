// SPDX-License-Identifier: Apache-2.0

use sprintr_prototype::{attributes, entities, info, prelude::*, span, start_legible};

entities! {
    /// Work item
    #[anonymous]
    item = "item";
}
attributes! {
    /// Item being processed
    active: entity(item) = "item.active";
}

/// Scenario: a role is given an entity of the wrong kind during recording.
/// Guarantees: the caller keeps its scope and result, and finish reports the gap.
#[test]
fn invalid_role_does_not_interrupt_the_application() {
    let recording = start_legible(std::io::sink(), 65536usize.try_into().unwrap()).unwrap();
    let work = || {
        let _span = span!("work")
            .with(active, &sprintr_prototype::schema::log_level::INFO)
            .enter();
        let _role = with!(active = &sprintr_prototype::schema::log_level::INFO).enter();
        let snapshot = sprintr_prototype::Context::current();
        assert!(snapshot.span().is_some());
        assert!(snapshot.get(&active).unwrap().is_none());
        info!("still working");
        Err::<(), _>("application error")
    };
    assert_eq!(work(), Err("application error"));
    assert!(
        recording
            .finish()
            .unwrap_err()
            .to_string()
            .contains("item.active")
    );
}
