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
    /// The resolved machine, empty when no machine covers its work centre.
    pub machine_ref: String,
    pub minutes: Decimal,
    pub need_date: Date,
    pub attributes: Attributes,
    /// A reason the job cannot be placed before the engine looks at it, such
    /// as `no_routing`; empty when it is complete.
    pub reason: &'static str,
}

/// A firmed job's capacity reservation: this machine, this day.
#[derive(Clone, Debug)]
pub struct Reservation {
    pub planned_order_id: i64,
    pub operation_number: i32,
    pub machine_ref: String,
    pub day: Date,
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

    let reserved: BTreeMap<(i64, i32), &Reservation> = snapshot
        .reserved
        .iter()
        .map(|reservation| {
            (
                (reservation.planned_order_id, reservation.operation_number),
                reservation,
            )
        })
        .collect();

    // Firmed jobs keep their machine and day; everything else is free.
    let mut pinned: BTreeMap<String, BTreeMap<Date, Vec<&Job>>> = BTreeMap::new();
    let mut free_by_machine: BTreeMap<String, Vec<&Job>> = BTreeMap::new();
    for (index, job) in snapshot.jobs.iter().enumerate() {
        if index >= MAX_JOBS {
            sequence.unscheduled.push(unscheduled(
                job,
                "job_limit",
                format!("Only the first {MAX_JOBS} jobs are sequenced in one run."),
            ));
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
        if let Some(reservation) = reserved.get(&(job.planned_order_id, job.operation_number)) {
            if days.contains(&reservation.day)
                && snapshot.machines.contains_key(&reservation.machine_ref)
            {
                pinned
                    .entry(reservation.machine_ref.clone())
                    .or_default()
                    .entry(reservation.day)
                    .or_default()
                    .push(job);
                continue;
            }
        }
        if !snapshot.machines.contains_key(&job.machine_ref) {
            sequence.unscheduled.push(unscheduled(
                job,
                "no_machine",
                "No machine covers this operation's work centre.".into(),
            ));
            continue;
        }
        free_by_machine
            .entry(job.machine_ref.clone())
            .or_default()
            .push(job);
    }

    for (machine_ref, machine) in &snapshot.machines {
        let mut candidates = free_by_machine.remove(machine_ref).unwrap_or_default();
        candidates.sort_by(|a, b| priority(a, b));
        let largest_day = days
            .iter()
            .map(|day| machine.capacity(*day))
            .max()
            .unwrap_or(Decimal::ZERO);
        let pinned_days = pinned.get(machine_ref);

        for day in &days {
            let capacity = machine.capacity(*day);
            let mut reserved_jobs: Vec<&Job> = pinned_days
                .and_then(|by_day| by_day.get(day))
                .cloned()
                .unwrap_or_default();
            reserved_jobs.sort_by(|a, b| priority(a, b));

            let mut placements = Vec::new();
            let mut minutes = Decimal::ZERO;
            let mut setup_total = Decimal::ZERO;
            let mut last: Option<Attributes> = None;
            for job in &reserved_jobs {
                let setup = match &last {
                    Some(attributes) => {
                        changeover(&snapshot.changeovers, attributes, &job.attributes)
                    }
                    None => Decimal::ZERO,
                };
                minutes += job.minutes;
                setup_total += setup;
                last = Some(job.attributes.clone());
                placements.push(Placement {
                    planned_order_id: job.planned_order_id,
                    operation_number: job.operation_number,
                    order_number: job.order_number.clone(),
                    item_ref: job.item_ref.clone(),
                    machine_ref: machine_ref.clone(),
                    day: *day,
                    position: i32::try_from(placements.len() + 1).unwrap_or(i32::MAX),
                    minutes: job.minutes,
                    changeover_minutes: setup,
                    attributes: job.attributes.clone(),
                    reserved: true,
                });
            }

            let remaining = (capacity - minutes - setup_total).max(Decimal::ZERO);
            let chosen = order_day(&candidates, remaining, last.as_ref(), &snapshot.changeovers);
            let mut taken = vec![false; candidates.len()];
            for (index, setup) in chosen {
                taken[index] = true;
                let job = candidates[index];
                minutes += job.minutes;
                setup_total += setup;
                placements.push(Placement {
                    planned_order_id: job.planned_order_id,
                    operation_number: job.operation_number,
                    order_number: job.order_number.clone(),
                    item_ref: job.item_ref.clone(),
                    machine_ref: machine_ref.clone(),
                    day: *day,
                    position: i32::try_from(placements.len() + 1).unwrap_or(i32::MAX),
                    minutes: job.minutes,
                    changeover_minutes: setup,
                    attributes: job.attributes.clone(),
                    reserved: false,
                });
            }
            let mut index = 0;
            candidates.retain(|_| {
                let keep = !taken[index];
                index += 1;
                keep
            });

            if placements.is_empty() {
                continue;
            }
            sequence.changeover_minutes += setup_total;
            sequence.days.push(DayPlan {
                machine_ref: machine_ref.clone(),
                day: *day,
                capacity,
                minutes,
                changeover_minutes: setup_total,
                over_capacity: minutes + setup_total > capacity,
                placements,
            });
        }

        for job in candidates {
            let (reason, detail) = if job.minutes > largest_day {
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
            };
            sequence.unscheduled.push(unscheduled(job, reason, detail));
        }
    }
    sequence
}
