# Planning sequencing

`planning/sequencing` is the finite capacity and changeover sequencing of the
Planning Domain: it takes an MRP run's planned orders, reserves machine
capacity day by day, orders each machine and day to minimise changeovers, and
records the schedule. It never calls another Domain and reads only Planning's
own tables.

## What a schedule reads

| Fact | From |
| --- | --- |
| Machines and their default daily capacity | `planning_sequencing_machines` |
| A day's capacity override | `planning_sequencing_machine_calendar` (0 closes the day) |
| Jobs, their minutes and work centre | `planning_mrp_planned_orders` (status `planned`, `order_kind='batch'`) joined to `planning_projections_routing` |
| Sequence attributes (colour, material…) | `planning_sequencing_order_attributes` |
| Changeover minutes between attribute values | `planning_sequencing_changeovers` |
| Firmed jobs | earlier schedules' jobs with `firm_state='firmed'` |

Factory publishes no machine or routing event yet, so machines and attributes
are entered in Planning's own tables, and the routing projection can be empty.
An operation whose item has no routing row is reported unscheduled with
`no_routing`; one whose work centre no machine covers is `no_machine`; one with
no minutes is `no_minutes`. None is ever given a silent zero.

## How the engine sequences

1. **Reserve the firmed jobs.** A firmed job whose machine and day are inside the
   new horizon keeps them and runs first on that machine and day. One whose day
   is outside the horizon (or whose machine is gone) is reported unscheduled as
   `firmed_elsewhere` with its machine and day; it is never sequenced again and
   its reservation is not released. Firmed jobs from other runs and jobs whose
   MRP orders have been firmed use their stored minutes on the original machine
   and day. They stay on their own schedules. Cancelling an order releases its
   capacity.
2. **Place day by day.** Days run in order and, within a day, each work centre's
   ready jobs are placed. A work centre may be covered by several machines: each
   job goes to the least-loaded matching machine that has room, ties going to the
   lower machine reference. Jobs are taken in need-date then order-number order;
   the rest overflow to the next day. Operations of one order stay in order: a
   later operation is never placed on an earlier day than an earlier one, and
   when an earlier operation cannot be placed the later one is reported with
   `precedence`. A job larger than every day is reported `too_large`, and one
   that the horizon cannot hold is reported `capacity`, with its minutes.
3. **Order the day.** Within a machine and day, jobs are ordered to minimise
   changeover from the matrix. Up to eight jobs on a day are ordered exactly:
   every order is tried, keeping the one that places the most jobs, has the
   least changeover, then comes first by order number. A larger day takes the
   least changeover that still fits, repeatedly.
4. **Never exceed capacity.** Job minutes plus the changeover of the chosen
   order are charged against the day; the exact search only keeps orders that
   fit. Only firmed jobs can push a day over its capacity (a calendar may have
   shrunk since they were firmed), and the day is flagged when they do; the
   schedule stores each day's capacity, used minutes and flag so the page can
   show them.

The engine is pure (`sequence(&Snapshot) -> Sequence`), so the same inputs
always give the same schedule and a run can be repeated exactly. The schedule
stores its whole input snapshot as JSON.

## The recorded schedule

`planning_sequencing_schedules` is one row per run with its input snapshot and
counts. `planning_sequencing_jobs` holds one row per planned-order operation:
placed (machine, day, position, minutes, changeover, attributes) or
unscheduled (reason and detail). A schedule is never edited except a job's
firm state and version.

## Firming

| Action | Capability | What it does |
| --- | --- | --- |
| Firm | `planning.sequencing.firm` | Reserves the job's machine and day for later schedules |
| Unfirm | `planning.sequencing.firm` | Releases the reservation |

Both lock the job row in the caller's transaction, recheck the company and
capability there, and refuse a stale version. At most one schedule may hold a
planned-order operation firmed; the database enforces it with a partial unique
index and the write refuses it with a readable conflict first. Firming creates
nothing outside Planning.

## Capabilities

| Key | Reach | Meaning |
| --- | --- | --- |
| `planning.sequencing.view` | company | Read schedules, machines, calendar, attributes and the matrix |
| `planning.sequencing.run` | company | Sequence a run, and set machines, calendar, attributes and changeovers |
| `planning.sequencing.firm` | company | Firm or unfirm a job |

The Staff role and Tenant Owner get all three.

## Pages

- `/planning/sequencing` records schedules and curates machines, their
  calendar, sequence attributes and the changeover matrix.
- `/planning/sequencing/{schedule}` is one schedule: its jobs per machine and
  day with firm and unfirm, and the unscheduled list with reasons.

Every page action goes through the same agent contract an agent calls, and
`PAGE_WRITES` declares each event. A control the person may not use is not
drawn.

## Agent operations

`planning.sequencing.schedule.list`, `.schedule.get`, `.schedule.create`,
`.machine.set`, `.calendar.set`, `.attribute.set`, `.changeover.set`,
`.changeover.remove`, `.job.firm` and `.job.unfirm`. The guide
`planning.sequencing` explains the model to an agent.

## Run the walkthrough

```sh
DATABASE_URL=postgres://… BILIBI_ENV=development cargo run -p bilibi-planning-sequencing-walkthrough
```

It proves the same result twice: composed (the Planning Domain mounted in the
Platform, through the real contracts and pages) and isolated (the pure engine
over a hand-built snapshot). It covers capacity respected with changeover
counted, the cheapest changeover order on a small known case, overflow reported
rather than dropped, a job with no routing reported, firming kept by the next
schedule inside the horizon, a firm reported firmed elsewhere outside it,
operation precedence, two machines sharing a work centre, unfirming, a
view-only planner refused at firm, and another company's schedule refused at
read and firm.
