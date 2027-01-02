# Planning

Planning is the Bilibi Domain where a manufacturer works out *what to make,
buy or move next*. It looks across the business: what customers ordered, what
suppliers are bringing, what the factory can build and what is already in
stock. It does that without importing any other Domain. Commerce, Supply Chain
and Factory publish events about what happened; Planning subscribes to them and
keeps its own copy of the facts it needs.

This repository is the Planning Domain, `bilibi-dom-planning`. It mounts into a
Bilibi Platform checkout at `apps/domains/planning`.

## What this slice does (PLN-MRP-1)

This first slice is the container and the read model:

- **The Domain skeleton:** `bilibi.container.toml`, one module
  (`planning/projections`), its migration, CI scripts and workflows, and a
  walkthrough fixture.
- **Event projections:** the module subscribes, through the Platform event
  seam only, to the published events of Commerce (sales orders and their
  deliveries and returns), Supply Chain (purchase orders, goods receipts,
  transfers) and Factory (valued stock movements). It keeps per-company copies
  of demand, supply, on-hand stock, BOM/formula lines and routing operations.
- **Replay-safe by construction:** every delivery lands once in an inbox keyed
  by the Platform's event id, and the projections are a fold over that inbox.
  Re-delivering an event changes nothing, and the whole projection can be
  rebuilt from scratch with the `planning.projections.rebuild` operation.
- **One read contract:** `planning.projections.item.list` and
  `planning.projections.item.get` return, per item and company, demand, supply,
  on hand and BOM components. The page and agents call the same read.
- **One page:** `/planning/projections` lists items with their projected
  demand, supply and stock; `/planning/projections/{item}` shows one item's
  lines, BOM and routing. Both work with a mouse and with touch, and both have
  a clear empty state.

## What PLN-MRP-2 adds

The MRP engine, `planning/mrp` (the AX `MasterPlan` and `ForPlan` work):

- **Multi-level BOM explosion:** demand is planned top-down by BOM level. Each
  item nets on hand and open supply, adds safety stock, applies its lot size
  and minimum, and offsets the start date by its lead time; a batch order
  explodes its components into the next level. See `mrp/README.md`.
- **Recorded runs:** every run keeps its inputs, horizon, item calculations,
  messages and the planned batch, purchase and transfer orders it proposes.
  The same inputs and projections give the same plan again.
- **Firming actions:** a planned order is firmed through the owning Domain's
  port when it is mounted, or through Planning's own
  `planning/mrp.planned_order_firmed` event, and cancelled while still planned.
- **Honest gaps:** the BOM is a Planning-owned input filled from the projection
  tables today. A make item with no BOM is reported as `no_bom`, never
  exploded as a silent zero.
- **Pages:** `/planning/mrp` records runs and item policies;
  `/planning/mrp/{run}` shows one run's planned orders with firm and cancel.

## What PLN-SEQ-1 adds

Machine sequencing, `planning/sequencing` (the AX `SeqPlan3` and `SeqPlan14`
work):

- **Finite capacity:** machines with a default daily capacity and a calendar
  that can override or close a day. Planned orders from an MRP run are placed
  day by day without exceeding capacity; overflow goes to the next day or is
  reported unscheduled with its reason, never dropped.
- **Attribute-based sequencing:** sequence attributes on planned orders
  (colour, material…) and a changeover matrix an operator sets. Within a
  machine and day, jobs are ordered to minimise changeover - exactly for a
  small day, greedily for a larger one.
- **Recorded and repeatable:** every schedule keeps its whole input snapshot,
  so the same inputs give the same schedule again.
- **Capacity reservations:** firming a job keeps its machine and day in later
  schedules (a new schedule carries the reservation forward); unfirming
  releases it. Only one schedule holds it at a time.
- **Honest gaps:** Factory publishes no machine or routing event yet, so
  machines and attributes are Planning-owned data and an operation without
  routing is reported, never given silent zero minutes.
- **Pages:** `/planning/sequencing` records schedules and curates machines,
  calendar, attributes and the matrix; `/planning/sequencing/{schedule}` shows
  one schedule per machine with firm and unfirm, and the unscheduled list.

All three slices read the projections built here and never reach into another
Domain.

## Running it

The repository is not buildable alone: it mounts into a Bilibi checkout.

```sh
# in a Bilibi Platform checkout
git clone <this repository> apps/domains/planning
python3 scripts/discover-modules.py
./bilibi start
```

CI runs the Platform's own gates with this Domain mounted:

```sh
DATABASE_URL=postgres://… ./scripts/domain-ci.sh
```

CI then runs the walkthroughs with only Planning mounted: all three on `main`,
and on a pull request only those its changed files can affect. To run them the
same way after building their binaries:

```sh
DATABASE_URL=postgres://… apps/domains/planning/scripts/run-walkthroughs.sh
```

The walkthrough proves the projections end to end on a disposable database.
With Commerce, Supply Chain and Factory mounted it raises a real sales order, a
real purchase order and a real warehouse transfer; with only Planning mounted
it records representative events instead.

```sh
DATABASE_URL=postgres://… BILIBI_ENV=development cargo run -p bilibi-planning-walkthrough
```

## Layout

```
bilibi.container.toml        Domain declaration (id planning, layer domain)
projections/                 the read model, bilibi-planning-projections
  migrations/                planning-projections-001-projections
  src/                       the fold, the subscriber, reads, operations, pages
  templates/                 the two read-only pages
  fixtures/walkthrough/      the projections proof
mrp/                         the MRP engine, bilibi-planning-mrp
  migrations/                planning-mrp-001-mrp
  src/                       the engine, inputs, reads, writes, operations, pages
  templates/                 the runs page and one run page
  fixtures/walkthrough/      the 3-level explosion, composed and isolated
sequencing/                  machine sequencing, bilibi-planning-sequencing
  migrations/                planning-sequencing-001-sequencing, planning-sequencing-002-job-minutes
  src/                       the engine, inputs, reads, writes, operations, pages
  templates/                 the schedules page and one schedule page
  fixtures/walkthrough/      capacity, changeover and overflow, composed and isolated
```

See `projections/README.md` for the events read, the payload fields used, and
the follow-ups where a publisher does not carry what Planning needs yet.
