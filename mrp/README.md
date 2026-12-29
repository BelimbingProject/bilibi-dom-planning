# Planning MRP

`planning/mrp` is the multi-level BOM explosion of the Planning Domain: it
reads Planning's own projections, plans each item from the top of its BOM
down, records the run, and lets a person firm a planned order into a real one.
It never calls another Domain to plan: the only outward step is firming, and
that is an optional port or an event.

## What one run reads

Only Planning's tables, in one company:

| Fact | From |
| --- | --- |
| Open sales demand | `planning_projections_demand` minus `planning_projections_fulfilment`, confirmed lines |
| Open supply | `planning_projections_supply`: item-linked approved/sent/partially received purchase orders, transfer shipments less receipts and shortfalls recorded at close |
| On hand | the sum of `planning_projections_stock` per item |
| BOM | the Planning BOM input, `planning_projections_bom` today |
| Item policy | `planning_mrp_policies`, or the run's defaults when an item has no row |

Only purchase lines with an item reference can reduce demand for that item.
Lines without a reference stay in unassigned supply. Planning nets the
open balance by item across the run, without filtering by delivery date.

The BOM is taken through the engine's `Snapshot`: the module owns the input
shape, and `inputs::load` fills it from the projection tables. Factory publishes
no formula event yet, so the BOM table can be empty. When a make item plans a
batch and has no BOM lines, the engine records a `no_bom` message saying so and
does not explode it; it never treats the missing BOM as zero components.

## How the engine plans

1. **Level.** Each item gets its low-level code: the longest BOM path above it.
   Items are planned in level order, so every parent requirement is in before
   the item is planned. A BOM cycle is cut at level 20 and reported.
2. **Requirement.** Independent demand is dated at the end of the horizon
   (`as_of + horizon_days`), because sales-order lines carry no requested date.
   A component is dated at its parent's order start, so each BOM level is
   offset by the level above it. Every item with a policy row is planned even
   with no demand: its requirement starts at zero, so safety stock and a
   negative on-hand balance still create one.
3. **Netting.** `net = gross + safety stock − on hand − open supply`, never
   below zero. On hand may be negative; a backorder increases the requirement.
4. **Lot sizing.** When the net is above zero, round it up to the item's lot
   size (0 is lot for lot), then raise it to the minimum order quantity. A zero
   net plans nothing, so a fully covered item gets no order.
5. **Order.** The kind is the policy source: `make` is a batch, `buy` a
   purchase, `transfer` a transfer. `auto` is make when the item has BOM lines
   and buy otherwise. Start is need date minus the item's lead time.
6. **Explosion.** A batch order adds `planned × BOM line quantity` to each
   component at the next level.

The engine is pure (`explode(&Snapshot) -> Plan`), so the same inputs always
give the same plan and a run can be repeated exactly.

## The recorded run

A run is one row in `planning_mrp_runs` with its input snapshot as JSON, plus:

- `planning_mrp_run_lines`: every planned item, with gross, on hand, supply,
  safety stock, net and planned quantity, need and start dates;
- `planning_mrp_messages`: what could not be planned (no BOM, BOM cycle,
  depth limit, item limit, quantity precision);
- `planning_mrp_planned_orders`: the actionable orders, each with a version.

Runs are never edited. Repeating a run creates a new one with the same inputs.

## Planned orders

| Action | Capability | What it does |
| --- | --- | --- |
| Firm | `planning.mrp.firm` | Asks the owning Domain's port when mounted, else records `planning/mrp.planned_order_firmed`; marks the order `firmed` with the version it read |
| Cancel | `planning.mrp.cancel` | Marks a still-planned order `cancelled`; nothing outside Planning changes |

Both lock the order row in the caller's transaction, recheck the company and
capability there, and refuse a stale version. A firmed or cancelled order is
never changed again.

The ports, asked by order kind:

| Kind | Port | Request |
| --- | --- | --- |
| `batch` | `factory/production.planned_order` | `company_id`, `planned_order_id`, `order_number`, `item_ref`, `order_kind`, `quantity`, `need_date`, `start_date`, `from_company_id` |
| `purchase` | `supply_chain/purchasing.planned_order` | the same |
| `transfer` | `supply_chain/warehouse.planned_transfer` | the same, with `from_company_id` |

An answer may carry `id`, `reference` or `order_number`; it is kept as the
order's `released_ref`. When no mounted module answers the port, Planning
records one event instead:

```
planning/mrp.planned_order_firmed  version 1
subject: planned_order:<id>
key:     firm:<id>:v<version>
payload: the request above
```

The owning Domain subscribes to that event to create the real order.

## Capabilities

| Key | Reach | Meaning |
| --- | --- | --- |
| `planning.mrp.view` | company | Read runs, orders, messages and policy |
| `planning.mrp.run` | company | Run MRP and set or remove item policy |
| `planning.mrp.firm` | company | Firm a planned order |
| `planning.mrp.cancel` | company | Cancel a planned order |

The Staff role gets all four; Tenant Owner gets all four too.

## Pages

- `/planning/mrp` records runs and item policies, with the run form.
- `/planning/mrp/{run}` is one run: inputs, messages, planned orders with firm
  and cancel, and the item-by-item netting.

Every page action goes through the same agent contract an agent calls, and
`PAGE_WRITES` declares each event. A control the person may not use is not
drawn.

## Agent operations

`planning.mrp.run.list`, `.run.get`, `.run.create`,
`.planned_order.firm`, `.planned_order.cancel`, `.policy.set` and
`.policy.remove`. The guide `planning.mrp` explains the model to an agent.

## Run the walkthrough

```sh
DATABASE_URL=postgres://… BILIBI_ENV=development cargo run -p bilibi-planning-mrp-walkthrough
```

It proves the same 3-level explosion twice: composed (the Planning Domain
mounted in the Platform, through the real contract and pages) and isolated
(the pure engine over a hand-built snapshot). It covers lead-time offsets,
lot sizes, a minimum, existing supply netting, independent demand at a lower
level, the no-BOM message, firming (port absent, so the event), cancelling and
a stale version.
