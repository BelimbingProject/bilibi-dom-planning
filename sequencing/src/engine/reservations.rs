use super::*;

fn snapshot() -> Snapshot {
    let day = Date::new(2026, 12, 7).unwrap();
    let machine = Machine {
        machine_ref: "Press".into(),
        minutes_per_day: Decimal::from(150),
        ..Machine::default()
    };
    Snapshot {
        as_of: day,
        horizon_days: 2,
        machines: BTreeMap::from([(machine.machine_ref.clone(), machine)]),
        reserved: vec![Reservation {
            planned_order_id: 1,
            operation_number: 10,
            machine_ref: "Press".into(),
            day,
            minutes: Decimal::from(100),
            attributes: Attributes::from([("colour".into(), "red".into())]),
        }],
        jobs: vec![Job {
            planned_order_id: 2,
            operation_number: 10,
            machine_ref: "Press".into(),
            minutes: Decimal::from(50),
            attributes: Attributes::from([("colour".into(), "blue".into())]),
            ..Job::default()
        }],
        ..Snapshot::default()
    }
}

#[test]
fn another_runs_firm_uses_capacity_without_becoming_a_job_in_this_run() {
    let mut input = snapshot();
    let result = sequence(&input);
    assert_eq!(result.scheduled(), 1);
    assert_eq!(result.days[0].minutes, Decimal::from(150));
    assert_eq!(result.days[0].placements[0].planned_order_id, 2);

    input.changeovers.insert(
        ("colour".into(), "red".into(), "blue".into()),
        Decimal::from(5),
    );
    let result = sequence(&input);
    assert_eq!(result.days[0].minutes, Decimal::from(100));
    assert!(result.days[0].placements.is_empty());
    assert_eq!(result.days[1].placements[0].planned_order_id, 2);
    assert_eq!(result.scheduled(), 1);

    input.reserved.clear();
    assert_eq!(sequence(&input).days[0].minutes, Decimal::from(50));
}

#[test]
fn a_matching_firm_charges_its_recorded_minutes_once() {
    let mut input = snapshot();
    input.jobs[0].planned_order_id = 1;
    let result = sequence(&input);
    assert_eq!(result.days[0].minutes, Decimal::from(100));
    assert!(!result.days[0].over_capacity);
    assert!(result.days[0].placements[0].reserved);
    assert_eq!(result.scheduled(), 1);
}
