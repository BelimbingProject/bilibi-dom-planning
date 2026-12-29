use super::*;

fn chain(second_machine: &str, room: i32) -> Sequence {
    let firm = Reservation {
        planned_order_id: 9,
        operation_number: 20,
        machine_ref: second_machine.into(),
        ..Reservation::default()
    };
    let operation = |number, machine: &str, minutes: i32| Job {
        planned_order_id: 9,
        operation_number: number,
        machine_ref: machine.into(),
        minutes: Decimal::from(minutes),
        ..Job::default()
    };
    let machines = ["A", "B"]
        .into_iter()
        .map(|name| {
            let machine = Machine {
                machine_ref: name.into(),
                minutes_per_day: Decimal::from(100),
                calendar: BTreeMap::from([
                    (firm.day, Decimal::from(room)),
                    (add_days(firm.day, 1), Decimal::from(200)),
                ]),
                ..Machine::default()
            };
            (name.to_owned(), machine)
        })
        .collect();
    sequence(&Snapshot {
        as_of: add_days(firm.day, -1),
        horizon_days: 3,
        machines,
        jobs: vec![operation(10, "A", 120), operation(20, second_machine, 50)],
        reserved: vec![firm],
        ..Snapshot::default()
    })
}

#[test]
fn predecessor_can_share_the_firm_day_on_another_machine() {
    let result = chain("B", 200);
    assert_eq!(result.scheduled(), 2);
    assert_eq!(result.days[0].day, result.days[1].day);
}

#[test]
fn predecessor_runs_first_on_the_same_machine() {
    let result = chain("A", 170);
    let jobs = &result.days[0].placements;
    assert_eq!(jobs.len(), 2);
    assert_eq!((jobs[0].operation_number, jobs[0].position), (10, 1));
    assert_eq!((jobs[1].operation_number, jobs[1].position), (20, 2));
    assert!(!jobs[0].reserved && jobs[1].reserved);
    assert!(!result.days[0].over_capacity);
}

#[test]
fn predecessor_cannot_run_after_the_firm_day() {
    let result = chain("B", 110);
    assert_eq!(result.scheduled(), 1);
    assert_eq!(result.unscheduled[0].reason, "precedence");
}
