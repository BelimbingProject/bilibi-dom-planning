# Planning projections

`planning/projections` is the read model of the Planning Domain. It listens to
events other Domains already publish, keeps its own copy of the facts, and
answers one question well: *for this company and item, what is demanded, what is
coming, what is on hand, and what is it made of?*

It never calls another Domain, never imports its crate and never reads its
tables. The whole contract between them is the event payloads listed below.

## The shape of the data

Six projection tables, the state row and the inbox:

| Table | Holds |
| --- | --- |
| `planning_projections_events` | The inbox: every delivered event once, with its payload. It is the replay source. |
| `planning_projections_demand` | One row per sales-order line, latest revision, with item, quantity and status. |
| `planning_projections_fulfilment` | What was delivered against, or returned to, an order line. Open demand is ordered − delivered + returned. |
| `planning_projections_supply` | Open commitments from purchase orders, goods receipts and transfers. |
| `planning_projections_stock` | A signed valued-movement ledger. On hand is its sum. |
| `planning_projections_bom` | Formula/BOM lines; `planning/mrp` reads them. |
| `planning_projections_routing` | Routing operations; `planning/sequencing` reads them. |
| `planning_projections_state` | One row per tenant: the last folded event and the last rebuild. |

All rows carry `tenant_id`, and every business row carries `company_id`. The
tables are additive: later slices add tables and columns, never reset them.

## Events read (versions 1 and 2 for Commerce order/return events; version 1 otherwise)

| Event | Fields used |
| --- | --- |
| `commerce/sales.order_status_changed` | `company_id`, `order_id`, `order_number`, `revision`, `order_status`, `lines[].line_number`, `.product_id`, `.product_code`, `.description`, `.unit`, `.quantity` |
| `commerce/sales.delivery_delivered` | `company_id`, `delivery_id`, `delivery_number`, `order_id`, `part_index`, `lines[].order_line_number`, `.quantity` |
| `commerce/sales.return_received` | `company_id`, `return_id`, `return_number`, `order_id`, `part_index`, `lines[].order_line_number`, `.quantity` |
| `supply_chain/purchasing.order_approved`, `.order_amended`, `.order_status_changed` | `company_id`, `order_id`, `order_number`, `order_status`, `lines[].id`, `.external_item_ref` (optional), `.quantity`, `.received_quantity`, `.unit`, `.superseded_by_amendment_id` |
| `supply_chain/receiving.goods_received`, `.receipt_reversed` | `company_id`, `receipt_id`, `receipt_number`, `kind`, `line.id`, `.external_item_ref` (optional), `.description`, `.unit`, `.received_quantity` |
| `supply_chain/warehouse.shipment_shipped` | `company_id`, `shipment_id`, `shipment_number`, `line.id`, `.item_ref`, `.description`, `.unit`, `.quantity` |
| `supply_chain/warehouse.receipt_received` | `company_id`, `receipt_id`, `receipt_number`, `destination_location_code`, `line.id`, `.item_ref`, `.description`, `.unit`, `.quantity` |
| `supply_chain/warehouse.order_closed` | `company_id`, `variance_line.shipment_id`, `.shipment_number`, `.shipment_line_id`, `.item_ref`, `.description`, `.unit`, `.variance_quantity` |
| `factory/inventory.cost_posted`, `.cost_reversed` | `company_id`, `movement_id`, `item_id`, `sku`, `quantity`, `native_unit_code`, `movement_kind`, `lot_code`, `analytical_dimensions.location_code` |

`commerce/sales.order_confirmed` carries the same per-line payload as
`order_status_changed`, so Planning reads only the latter: reading both would
count one confirmation twice. `order_created` and `order_transitioned` carry no
lines, so they add nothing to a projection and are not read.

Each event is parsed defensively: ids must be positive, quantities are exact
decimals with at most four places, and text is bounded before it is stored.

## Why it is idempotent and replayable

A delivery runs in its own transaction. The subscriber first inserts
`(tenant_id, event_id)` into the inbox with `ON CONFLICT DO NOTHING`; when the
row already exists it writes nothing and returns. The projection writes then
use natural keys (`order line`, `source line`, `movement id`) with an
`ON CONFLICT` update fenced by the source revision or the event id, so an older
replayed event cannot overwrite a newer one. The stock ledger is keyed by the
publisher's movement id and inserts once.

The rebuild operation clears the derived tables and folds the inbox again in
recording order, in one transaction. Because the fold is the same function the
subscriber uses, a rebuild reproduces the projection exactly. The walkthrough
proves both facts: it re-delivers an event and compares the inbox, demand,
supply, stock and fulfilment totals, then rebuilds and compares them again.

For transfers closed before Planning subscribed to warehouse closes, replay
`planning/projections.inbound` through `base.events.replay` from the earliest
affected event or time. Follow `next` through all batches. A projection rebuild
alone reads only the inbox and cannot recover missing close events.

## The read contract

`planning.projections.item.list` takes `company_id`, an optional `search`, and
`limit`/`offset`. `planning.projections.item.get` takes `company_id` and
`item_ref`. Both require `planning.projections.view` on a company the person can
work in, and return exact decimal strings:

- demand: open sales-order quantity per item (ordered minus delivered plus
  returned, per order line);
- supply: open commitments per item, counting each physical good once: a
  purchase-order line is ordered minus received (never below zero), and a
  transfer line is shipped minus received minus any shortfall recorded at
  close. Only the received quantity moves to on hand;
- on hand: the sum of the stock ledger per item, which holds valued Factory
  movements and received transfers;
- BOM components and routing operations;
- skipped events: kept inbox rows whose company is no longer live. They are
  acknowledged and never folded, so one deleted company cannot block a
  rebuild or retry a delivery forever.

Supply lines whose publisher carries no item reference are kept and reported
under `unassigned_supply` rather than dropped.

`planning.projections.rebuild` takes no input and requires
`planning.projections.rebuild` (a tenant capability).

The pages `/planning/projections` and `/planning/projections/{item}` call the
same queries, and show a no-desk or nothing-projected empty state instead of an
error.

## Follow-ups: what a publisher does not carry yet

Planning lists these instead of reaching into another Domain:

1. **Factory formula/BOM and routing changes have no event.** Factory publishes
   only its inventory cost events today, so `planning_projections_bom` and
   `planning_projections_routing` stay empty. A `factory/product_definition.formula_published`
   and `.routing_published` event (with the product, lines and revision) would
   fill them.
2. **Some supply lines have no item reference.** Purchasing publishes
   `external_item_ref` on each order line. Older events, orders with no
   reference and receiving events without one stay unassigned. Planning
   never matches descriptions. Only the order's outstanding quantity counts
   as supply. A separate receipt does not reduce it a second time.
3. **Factory stock events are valued postings, not every movement.** A movement
   with zero cost records no event, so the Factory part of on hand is valued
   stock, not the physical count; received transfers are physical. A
   stock-movement event from Factory inventory, and a rule that stops a
   transfer receipt and a later Factory valuation from counting the same goods
   twice, would close that gap.
4. **Sales demand is not netted against deliveries of cancelled documents.**
   Deliveries and returns are netted as published; a cancelled delivery's own
   reversal event is not projected yet.

## Working on it

- Add a new event by adding it to the subscriber's `On` list, to
  `project::apply`, and to the table above. Never write a projection table from
  anywhere but the fold.
- Run the walkthrough on a disposable database:
  `DATABASE_URL=… BILIBI_ENV=development cargo run -p bilibi-planning-walkthrough`.
  With Commerce, Supply Chain and Factory mounted it drives their real
  operations; alone it records representative events.
