//! The sequencing engine: finite capacity reservation and attribute-based
//! sequencing over one snapshot of Planning's own facts.
//!
//! It is pure (no database, no clock): the caller loads a [`Snapshot`] and
//! stores the [`Sequence`] it returns, so the same inputs always produce the
//! same schedule and a run can be repeated exactly.
//!
//! Every job is placed, or reported with a reason: nothing is silently
//! dropped. Firmed jobs keep their machine and day and are sequenced first;
//! the rest fill each machine's remaining calendar capacity day by day. Within
//! a machine and day the jobs are ordered to minimise changeover from the
//! changeover matrix, exactly when the day is small enough to try every order.
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::BTreeMap;

/// The most jobs one run sequences; a larger run is cut and reported.
pub const MAX_JOBS: usize = 2000;
/// The longest horizon one run schedules over.
pub const MAX_HORIZON_DAYS: i32 = 365;
/// A machine and day with at most this many jobs is ordered exactly.
pub const EXACT_LIMIT: usize = 8;

/// Attribute code and value pairs of one planned order.
pub type Attributes = BTreeMap<String, String>;
/// Changeover minutes keyed by (attribute code, from value, to value).
pub type Changeovers = BTreeMap<(String, String, String), Decimal>;

/// Days from `date`, saturating at the calendar's limits.
pub fn add_days(date: Date, days: i32) -> Date {
    date.checked_add(jiff::Span::new().days(i64::from(days)))
        .unwrap_or(date)
}

/// One machine with its default daily capacity and any day overrides.
#[derive(Clone, Debug, Default)]
pub struct Machine {
    pub id: i64,
    pub machine_ref: String,
    pub work_centre_ref: String,
    pub minutes_per_day: Decimal,
    pub calendar: BTreeMap<Date, Decimal>,
}

impl Machine {
    /// A day's capacity: its calendar row when there is one, else the default.
    pub fn capacity(&self, day: Date) -> Decimal {
        self.calendar
            .get(&day)
            .copied()
            .unwrap_or(self.minutes_per_day)
    }
}

/// One planned-order operation to place: its machine, its minutes and the
/// attributes that drive its changeovers.
#[derive(Clone, Debug, Default)]
pub struct Job {
    pub planned_order_id: i64,
    pub operation_number: i32,
    pub order_number: String,
    pub item_ref: String,
    /// The exact machine when one is fixed, empty when the work centre chooses
    /// among its machines.
    pub machine_ref: String,
    /// The routing operation's work centre; several machines may cover it.
    pub work_centre_ref: String,
    pub minutes: Decimal,
    pub need_date: Date,
    pub attributes: Attributes,
    /// A reason the job cannot be placed before the engine looks at it, such
    /// as `no_routing`; empty when it is complete.
    pub reason: &'static str,
}

/// A firmed job's capacity reservation: this machine, this day.
#[derive(Clone, Debug, Default)]
pub struct Reservation {
    pub planned_order_id: i64,
    pub operation_number: i32,
    pub machine_ref: String,
    pub day: Date,
    pub minutes: Decimal,
    pub attributes: Attributes,
}

/// Everything one run reads: Planning's own machines, jobs, reservations and
/// changeover settings.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub as_of: Date,
    pub horizon_days: i32,
    pub machines: BTreeMap<String, Machine>,
    pub jobs: Vec<Job>,
    pub reserved: Vec<Reservation>,
    pub changeovers: Changeovers,
}

/// One job placed in the schedule.
#[derive(Clone, Debug)]
pub struct Placement {
    pub planned_order_id: i64,
    pub operation_number: i32,
    pub order_number: String,
    pub item_ref: String,
    pub machine_ref: String,
    pub day: Date,
    pub position: i32,
    pub minutes: Decimal,
    pub changeover_minutes: Decimal,
    pub attributes: Attributes,
    pub reserved: bool,
}

/// A job the run could not place, and why.
#[derive(Clone, Debug)]
pub struct Unscheduled {
    pub planned_order_id: i64,
    pub operation_number: i32,
    pub order_number: String,
    pub item_ref: String,
    pub minutes: Decimal,
    pub reason: &'static str,
    pub detail: String,
}

/// One machine and day of the schedule.
#[derive(Clone, Debug)]
pub struct DayPlan {
    pub machine_ref: String,
    pub day: Date,
    pub capacity: Decimal,
    pub minutes: Decimal,
    pub changeover_minutes: Decimal,
    /// True when firmed jobs alone need more than the day's capacity.
    pub over_capacity: bool,
    pub placements: Vec<Placement>,
}

/// The whole recorded result.
#[derive(Clone, Debug, Default)]
pub struct Sequence {
    pub days: Vec<DayPlan>,
    pub unscheduled: Vec<Unscheduled>,
    pub changeover_minutes: Decimal,
}

impl Sequence {
    pub fn scheduled(&self) -> usize {
        self.days.iter().map(|day| day.placements.len()).sum()
    }

    pub fn placements(&self) -> impl Iterator<Item = &Placement> {
        self.days.iter().flat_map(|day| day.placements.iter())
    }
}

/// Changeover minutes between two jobs' attributes: every attribute both jobs
/// carry is looked up in the matrix, and a missing pair costs nothing.
pub fn changeover(changeovers: &Changeovers, from: &Attributes, to: &Attributes) -> Decimal {
    let mut total = Decimal::ZERO;
    for (code, from_value) in from {
        let Some(to_value) = to.get(code) else {
            continue;
        };
        if from_value == to_value {
            continue;
        }
        if let Some(minutes) =
            changeovers.get(&(code.clone(), from_value.clone(), to_value.clone()))
        {
            total += *minutes;
        }
    }
    total
}

/// The attributes as one display string, `code=value` pairs in code order.
pub fn attribute_text(attributes: &Attributes) -> String {
    attributes
        .iter()
        .map(|(code, value)| format!("{code}={value}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn unscheduled(job: &Job, reason: &'static str, detail: String) -> Unscheduled {
    Unscheduled {
        planned_order_id: job.planned_order_id,
        operation_number: job.operation_number,
        order_number: job.order_number.clone(),
        item_ref: job.item_ref.clone(),
        minutes: job.minutes,
        reason,
        detail,
    }
}

fn priority(a: &Job, b: &Job) -> std::cmp::Ordering {
    (a.need_date, &a.order_number, a.operation_number).cmp(&(
        b.need_date,
        &b.order_number,
        b.operation_number,
    ))
}

/// Sequences one machine and day. Returns the chosen job indices with their
/// changeover from the job before. Firmed jobs are not in `jobs`: the caller
/// sequences them first and passes their last attributes as `start`.
fn order_day(
    jobs: &[&Job],
    capacity: Decimal,
    start: Option<&Attributes>,
    changeovers: &Changeovers,
) -> Vec<(usize, Decimal)> {
    if jobs.is_empty() || capacity <= Decimal::ZERO {
        return Vec::new();
    }
    if jobs.len() <= EXACT_LIMIT {
        exact(jobs, capacity, start, changeovers)
    } else {
        greedy(jobs, capacity, start, changeovers)
    }
}

/// Tries every order of a small day, keeping the one that places the most jobs,
/// then has the least changeover, then comes first by order number.
/// The best order found for a day: how many jobs it places, its changeover
/// minutes, the order numbers it places and each job's changeover.
type BestDay = (usize, Decimal, Vec<String>, Vec<(usize, Decimal)>);

fn exact(
    jobs: &[&Job],
    capacity: Decimal,
    start: Option<&Attributes>,
    changeovers: &Changeovers,
) -> Vec<(usize, Decimal)> {
    let n = jobs.len();
    let mut indices: Vec<usize> = (0..n).collect();
    let mut best: Option<BestDay> = None;
    permute(&mut indices, 0, &mut |order| {
        let mut used = Decimal::ZERO;
        let mut last = start.cloned();
        let mut placed = Vec::new();
        let mut numbers = Vec::new();
        for &index in order {
            let job = jobs[index];
            let setup = match &last {
                Some(attributes) => changeover(changeovers, attributes, &job.attributes),
                None => Decimal::ZERO,
            };
            if used + setup + job.minutes > capacity {
                break;
            }
            used += setup + job.minutes;
            placed.push((index, setup));
            numbers.push(job.order_number.clone());
            last = Some(job.attributes.clone());
        }
        let total: Decimal = placed.iter().map(|(_, setup)| *setup).sum();
        let better = match &best {
            None => true,
            Some((count, cost, best_numbers, _)) => {
                placed.len() > *count
                    || (placed.len() == *count
                        && (total < *cost || (total == *cost && numbers < *best_numbers)))
            }
        };
        if better {
            best = Some((placed.len(), total, numbers, placed));
        }
    });
    best.map(|(_, _, _, placed)| placed).unwrap_or_default()
}

/// Heap's algorithm over the indices, calling `visit` for every full order.
fn permute(indices: &mut [usize], at: usize, visit: &mut impl FnMut(&[usize])) {
    if at + 1 == indices.len() {
        visit(indices);
        return;
    }
    for index in at..indices.len() {
        indices.swap(at, index);
        permute(indices, at + 1, visit);
        indices.swap(at, index);
    }
}

/// For a day too large to try every order: repeatedly take the job with the
/// least changeover that still fits, breaking ties by order number.
fn greedy(
    jobs: &[&Job],
    capacity: Decimal,
    start: Option<&Attributes>,
    changeovers: &Changeovers,
) -> Vec<(usize, Decimal)> {
    let mut remaining: Vec<usize> = (0..jobs.len()).collect();
    let mut last = start.cloned();
    let mut used = Decimal::ZERO;
    let mut placed = Vec::new();
    loop {
        let mut choice: Option<(usize, Decimal)> = None;
        for &index in &remaining {
            let setup = match &last {
                Some(attributes) => changeover(changeovers, attributes, &jobs[index].attributes),
                None => Decimal::ZERO,
            };
            if used + setup + jobs[index].minutes > capacity {
                continue;
            }
            let better = match choice {
                None => true,
                Some((chosen, cost)) => {
                    setup < cost
                        || (setup == cost && jobs[index].order_number < jobs[chosen].order_number)
                }
            };
            if better {
                choice = Some((index, setup));
            }
        }
        let Some((index, setup)) = choice else {
            break;
        };
        used += setup + jobs[index].minutes;
        last = Some(jobs[index].attributes.clone());
        placed.push((index, setup));
        remaining.retain(|&other| other != index);
    }
    placed
}

/// Places every job on a machine and day within the calendar capacity, then
/// orders each day to minimise changeover.
pub fn sequence(snapshot: &Snapshot) -> Sequence {
    let mut sequence = Sequence::default();
    let horizon_days = snapshot.horizon_days.clamp(0, MAX_HORIZON_DAYS);
    let days: Vec<Date> = (0..horizon_days)
        .map(|offset| add_days(snapshot.as_of, offset))
        .collect();
    if days.is_empty() {
        for job in &snapshot.jobs {
            sequence.unscheduled.push(unscheduled(
                job,
                "capacity",
                "The horizon has no days to schedule in.".into(),
            ));
        }
        return sequence;
    }

    let mut reserved: BTreeMap<(i64, i32), &Reservation> = snapshot
        .reserved
        .iter()
        .map(|reservation| {
            (
                (reservation.planned_order_id, reservation.operation_number),
                reservation,
            )
        })
        .collect();

    let mut chain: BTreeMap<i64, Vec<&Job>> = BTreeMap::new();
    for job in &snapshot.jobs {
        chain.entry(job.planned_order_id).or_default().push(job);
    }
    for operations in chain.values_mut() {
        operations.sort_by_key(|job| job.operation_number);
    }

    let mut pinned: BTreeMap<String, BTreeMap<Date, Vec<Job>>> = BTreeMap::new();
    let mut remaining: Vec<&Job> = Vec::new();
    let mut placed: BTreeMap<(i64, i32), Date> = BTreeMap::new();
    let mut deadlines: BTreeMap<(i64, i32), Date> = BTreeMap::new();

    for (index, job) in snapshot.jobs.iter().enumerate() {
        if index >= MAX_JOBS {
            sequence.unscheduled.push(unscheduled(
                job,
                "job_limit",
                format!("Only the first {MAX_JOBS} jobs are sequenced in one run."),
            ));
            continue;
        }
        if let Some(reservation) = reserved.remove(&job_key(job)) {
            if days.contains(&reservation.day)
                && snapshot.machines.contains_key(&reservation.machine_ref)
            {
                pinned
                    .entry(reservation.machine_ref.clone())
                    .or_default()
                    .entry(reservation.day)
                    .or_default()
                    .push(Job {
                        minutes: reservation.minutes,
                        ..job.clone()
                    });
            } else {
                sequence.unscheduled.push(unscheduled(
                    job,
                    "firmed_elsewhere",
                    format!(
                        "Firmed on {} for {}, outside this schedule's horizon or machines.",
                        reservation.machine_ref, reservation.day
                    ),
                ));
            }
            continue;
        }
        if !job.reason.is_empty() {
            sequence.unscheduled.push(unscheduled(
                job,
                job.reason,
                match job.reason {
                    "no_routing" => {
                        "No routing operation is projected for this item, so nothing says how long it takes."
                            .into()
                    }
                    _ => "This operation cannot be scheduled yet.".into(),
                },
            ));
            continue;
        }
        if job.minutes <= Decimal::ZERO {
            sequence.unscheduled.push(unscheduled(
                job,
                "no_minutes",
                "No routing minutes are projected for this operation.".into(),
            ));
            continue;
        }
        if matching_machines(&snapshot.machines, job).is_empty() {
            sequence.unscheduled.push(unscheduled(
                job,
                "no_machine",
                "No machine covers this operation's work centre.".into(),
            ));
            continue;
        }
        remaining.push(job);
    }

    // Reservations without a job in this run still use capacity. Keep them on
    // their original schedule: saving a reserved placement transfers its firm.
    let mut other_work: BTreeMap<Date, Vec<&Reservation>> = BTreeMap::new();
    for reservation in reserved.into_values() {
        other_work
            .entry(reservation.day)
            .or_default()
            .push(reservation);
    }

    for day in &days {
        let mut states: BTreeMap<String, DayState> = snapshot
            .machines
            .iter()
            .map(|(machine_ref, machine)| {
                (
                    machine_ref.clone(),
                    DayState {
                        capacity: machine.capacity(*day),
                        ..DayState::default()
                    },
                )
            })
            .collect();

        for reservation in other_work.remove(day).unwrap_or_default() {
            if let Some(state) = states.get_mut(&reservation.machine_ref) {
                state.reserve(
                    reservation.minutes,
                    &reservation.attributes,
                    &snapshot.changeovers,
                );
            }
        }
        for (machine_ref, by_day) in &mut pinned {
            let Some(state) = states.get_mut(machine_ref) else {
                continue;
            };
            let mut jobs = by_day.remove(day).unwrap_or_default();
            jobs.sort_by(priority);
            for job in jobs {
                let setup = state.reserve(job.minutes, &job.attributes, &snapshot.changeovers);
                let position = i32::try_from(state.placements.len() + 1).unwrap_or(i32::MAX);
                state.placements.push(Placement {
                    planned_order_id: job.planned_order_id,
                    operation_number: job.operation_number,
                    order_number: job.order_number.clone(),
                    item_ref: job.item_ref.clone(),
                    machine_ref: machine_ref.clone(),
                    day: *day,
                    position,
                    minutes: job.minutes,
                    changeover_minutes: setup,
                    attributes: job.attributes.clone(),
                    reserved: true,
                });
                placed.insert(job_key(&job), *day);
                if let Some(operations) = chain.get(&job.planned_order_id) {
                    for earlier in operations
                        .iter()
                        .filter(|earlier| earlier.operation_number < job.operation_number)
                    {
                        let key = job_key(earlier);
                        if !placed.contains_key(&key) {
                            deadlines
                                .entry(key)
                                .and_modify(|deadline| *deadline = (*deadline).min(*day))
                                .or_insert(*day);
                        }
                    }
                }
            }
        }

        loop {
            let mut groups: BTreeMap<JobGroup, Vec<&Job>> = BTreeMap::new();
            for &job in &remaining {
                if !ready(job, &chain, &placed) {
                    continue;
                }
                if deadlines
                    .get(&job_key(job))
                    .is_some_and(|deadline| day > deadline)
                {
                    continue;
                }
                let group = if job.work_centre_ref.is_empty() {
                    JobGroup::Machine(job.machine_ref.clone())
                } else {
                    JobGroup::WorkCentre(job.work_centre_ref.clone())
                };
                groups.entry(group).or_default().push(job);
            }
            if groups.is_empty() {
                break;
            }
            let mut placed_any = false;
            for (group, mut jobs) in groups {
                jobs.sort_by(|a, b| priority(a, b));
                let machine_refs: Vec<String> = match &group {
                    JobGroup::WorkCentre(work_centre) => snapshot
                        .machines
                        .values()
                        .filter(|machine| &machine.work_centre_ref == work_centre)
                        .map(|machine| machine.machine_ref.clone())
                        .collect(),
                    JobGroup::Machine(machine_ref) => vec![machine_ref.clone()],
                };
                let mut loads: BTreeMap<String, Decimal> = machine_refs
                    .iter()
                    .map(|machine_ref| {
                        let state = &states[machine_ref];
                        (machine_ref.clone(), state.minutes + state.setup_total)
                    })
                    .collect();
                let mut assigned: BTreeMap<String, Vec<&Job>> = BTreeMap::new();
                for job in jobs {
                    let mut choice: Option<String> = None;
                    let due_today = deadlines.get(&job_key(job)) == Some(day);
                    for machine_ref in &machine_refs {
                        let state = &states[machine_ref];
                        let room = state.capacity - state.minutes - state.setup_total;
                        let setup = if due_today && state.successor(job).is_some() {
                            Decimal::ZERO
                        } else {
                            state.last.as_ref().map_or(Decimal::ZERO, |attributes| {
                                changeover(&snapshot.changeovers, attributes, &job.attributes)
                            })
                        };
                        if room < setup + job.minutes {
                            continue;
                        }
                        let better = match &choice {
                            None => true,
                            Some(chosen) => {
                                loads[machine_ref] < loads[chosen]
                                    || (loads[machine_ref] == loads[chosen] && machine_ref < chosen)
                            }
                        };
                        if better {
                            choice = Some(machine_ref.clone());
                        }
                    }
                    if let Some(machine_ref) = choice {
                        if due_today {
                            let state = states.get_mut(&machine_ref).expect("chosen machine");
                            if let Some(index) = state.successor(job) {
                                state.insert_before(index, job);
                                *loads.get_mut(&machine_ref).expect("chosen machine") +=
                                    job.minutes;
                                placed.insert(job_key(job), *day);
                                placed_any = true;
                                continue;
                            }
                        }
                        let setup = match &states[&machine_ref].last {
                            Some(attributes) => {
                                changeover(&snapshot.changeovers, attributes, &job.attributes)
                            }
                            None => Decimal::ZERO,
                        };
                        *loads.get_mut(&machine_ref).expect("chosen machine") +=
                            setup + job.minutes;
                        assigned.entry(machine_ref).or_default().push(job);
                    }
                }
                for (machine_ref, jobs) in assigned {
                    let state = states.get_mut(&machine_ref).expect("assigned machine");
                    let room =
                        (state.capacity - state.minutes - state.setup_total).max(Decimal::ZERO);
                    let chosen = order_day(&jobs, room, state.last.as_ref(), &snapshot.changeovers);
                    for (index, setup) in chosen {
                        let job = jobs[index];
                        state.minutes += job.minutes;
                        state.setup_total += setup;
                        state.last = Some(job.attributes.clone());
                        let position =
                            i32::try_from(state.placements.len() + 1).unwrap_or(i32::MAX);
                        state.placements.push(Placement {
                            planned_order_id: job.planned_order_id,
                            operation_number: job.operation_number,
                            order_number: job.order_number.clone(),
                            item_ref: job.item_ref.clone(),
                            machine_ref: machine_ref.clone(),
                            day: *day,
                            position,
                            minutes: job.minutes,
                            changeover_minutes: setup,
                            attributes: job.attributes.clone(),
                            reserved: false,
                        });
                        placed.insert(job_key(job), *day);
                        placed_any = true;
                    }
                }
            }
            remaining.retain(|job| !placed.contains_key(&job_key(job)));
            if !placed_any {
                break;
            }
        }

        for (machine_ref, state) in states {
            if state.placements.is_empty() && state.minutes.is_zero() {
                continue;
            }
            sequence.changeover_minutes += state.setup_total;
            sequence.days.push(DayPlan {
                machine_ref,
                day: *day,
                capacity: state.capacity,
                minutes: state.minutes,
                changeover_minutes: state.setup_total,
                over_capacity: state.minutes + state.setup_total > state.capacity,
                placements: state.placements,
            });
        }
    }

    for job in remaining {
        let key = job_key(job);
        let (reason, detail) = if let Some(operation) = earlier_unplaced(job, &chain, &placed) {
            (
                "precedence",
                format!(
                    "Operation {operation} of this order is not placed, so this operation cannot run before it."
                ),
            )
        } else if let Some(deadline) = deadlines.get(&key) {
            (
                "precedence",
                format!("No room before the operation firmed on {deadline}."),
            )
        } else {
            let largest_day = matching_machines(&snapshot.machines, job)
                .iter()
                .map(|machine| {
                    days.iter()
                        .map(|day| machine.capacity(*day))
                        .max()
                        .unwrap_or(Decimal::ZERO)
                })
                .max()
                .unwrap_or(Decimal::ZERO);
            if job.minutes > largest_day {
                (
                    "too_large",
                    format!(
                        "Needs {} minutes; the machine's largest day is {} minutes.",
                        job.minutes.normalize(),
                        largest_day.normalize()
                    ),
                )
            } else {
                (
                    "capacity",
                    format!(
                        "No free capacity left in the {horizon_days}-day horizon; it needs {} minutes.",
                        job.minutes.normalize()
                    ),
                )
            }
        };
        sequence.unscheduled.push(unscheduled(job, reason, detail));
    }
    sequence
}

fn job_key(job: &Job) -> (i64, i32) {
    (job.planned_order_id, job.operation_number)
}

#[derive(Default)]
struct DayState {
    capacity: Decimal,
    placements: Vec<Placement>,
    minutes: Decimal,
    setup_total: Decimal,
    last: Option<Attributes>,
}

impl DayState {
    fn reserve(
        &mut self,
        minutes: Decimal,
        attributes: &Attributes,
        changeovers: &Changeovers,
    ) -> Decimal {
        let setup = self.last.as_ref().map_or(Decimal::ZERO, |last| {
            changeover(changeovers, last, attributes)
        });
        self.minutes += minutes;
        self.setup_total += setup;
        self.last = Some(attributes.clone());
        setup
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum JobGroup {
    WorkCentre(String),
    Machine(String),
}

impl DayState {
    fn successor(&self, job: &Job) -> Option<usize> {
        self.placements.iter().position(|p| {
            p.reserved
                && p.planned_order_id == job.planned_order_id
                && p.operation_number > job.operation_number
        })
    }

    fn insert_before(&mut self, index: usize, job: &Job) {
        // Attributes belong to the order. Move the incoming changeover to
        // its first operation; adjacent operations need no extra changeover.
        let successor = &mut self.placements[index];
        let placement = Placement {
            operation_number: job.operation_number,
            minutes: job.minutes,
            reserved: false,
            ..successor.clone()
        };
        successor.changeover_minutes = Decimal::ZERO;
        for later in &mut self.placements[index..] {
            later.position += 1;
        }
        self.placements.insert(index, placement);
        self.minutes += job.minutes;
    }
}

fn matching_machines<'a>(machines: &'a BTreeMap<String, Machine>, job: &Job) -> Vec<&'a Machine> {
    if !job.work_centre_ref.is_empty() {
        machines
            .values()
            .filter(|machine| machine.work_centre_ref == job.work_centre_ref)
            .collect()
    } else {
        machines.get(&job.machine_ref).into_iter().collect()
    }
}

fn ready(job: &Job, chain: &BTreeMap<i64, Vec<&Job>>, placed: &BTreeMap<(i64, i32), Date>) -> bool {
    chain
        .get(&job.planned_order_id)
        .map(|operations| operations.iter())
        .into_iter()
        .flatten()
        .copied()
        .filter(|earlier| earlier.operation_number < job.operation_number)
        .all(|earlier| placed.contains_key(&job_key(earlier)))
}

fn earlier_unplaced(
    job: &Job,
    chain: &BTreeMap<i64, Vec<&Job>>,
    placed: &BTreeMap<(i64, i32), Date>,
) -> Option<i32> {
    chain
        .get(&job.planned_order_id)
        .map(|operations| operations.iter())
        .into_iter()
        .flatten()
        .copied()
        .filter(|earlier| earlier.operation_number < job.operation_number)
        .find(|earlier| !placed.contains_key(&job_key(earlier)))
        .map(|earlier| earlier.operation_number)
}
