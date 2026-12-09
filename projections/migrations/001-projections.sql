-- Planning projections: a read-only copy of the facts Planning needs from
-- Commerce, Supply Chain and Factory, kept from their published events.
-- Every company-owned row carries tenant_id and company_id. Tables are
-- additive so later MRP (PLN-MRP-2) and sequencing (PLN-SEQ-1) slices can add
-- columns and their own tables without a reset.

-- The inbox is the replay source: one row per delivered event, with the
-- payload kept. Projections are a fold over it, so a rebuild clears the
-- derived tables and folds this table again in id order.
CREATE TABLE planning_projections_events (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  event_id bigint NOT NULL,
  event_name varchar(120) NOT NULL,
  event_version integer NOT NULL,
  event_key varchar(200) NOT NULL,
  subject varchar(200) NOT NULL,
  company_id bigint NOT NULL,
  payload jsonb NOT NULL,
  recorded_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_events_event_unique UNIQUE (tenant_id, event_id),
  CONSTRAINT planning_projections_events_ids CHECK (event_id > 0 AND company_id > 0),
  CONSTRAINT planning_projections_events_version CHECK (event_version > 0)
);
CREATE INDEX planning_projections_events_company_index
  ON planning_projections_events (tenant_id, company_id, event_name, id);

-- One row per source document line, holding its latest state. A revision
-- guard keeps a replayed older event from overwriting a newer one.
CREATE TABLE planning_projections_demand (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  source varchar(40) NOT NULL,
  source_id bigint NOT NULL,
  source_number varchar(64) NOT NULL DEFAULT '',
  line_number integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  item_id bigint,
  description varchar(500) NOT NULL DEFAULT '',
  unit varchar(20) NOT NULL DEFAULT '',
  quantity numeric(20, 4) NOT NULL,
  status varchar(20) NOT NULL,
  revision bigint NOT NULL DEFAULT 0,
  event_id bigint NOT NULL,
  occurred_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_demand_key
    UNIQUE (tenant_id, company_id, source, source_id, line_number),
  CONSTRAINT planning_projections_demand_quantity CHECK (quantity >= 0),
  CONSTRAINT planning_projections_demand_line CHECK (line_number > 0)
);
CREATE INDEX planning_projections_demand_item_index
  ON planning_projections_demand (tenant_id, company_id, item_ref);

-- What has already left against an order line, and what came back, so open
-- demand is the order line minus its net fulfilment.
CREATE TABLE planning_projections_fulfilment (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  source varchar(40) NOT NULL,
  source_id bigint NOT NULL,
  source_number varchar(64) NOT NULL DEFAULT '',
  order_id bigint NOT NULL,
  order_line_number integer NOT NULL,
  part_index integer NOT NULL DEFAULT 1,
  quantity numeric(20, 4) NOT NULL,
  event_id bigint NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_fulfilment_key
    UNIQUE (tenant_id, company_id, source, source_id, part_index, order_line_number),
  CONSTRAINT planning_projections_fulfilment_ids
    CHECK (order_id > 0 AND order_line_number > 0 AND part_index > 0)
);
CREATE INDEX planning_projections_fulfilment_order_index
  ON planning_projections_fulfilment (tenant_id, company_id, order_id, order_line_number);

-- Open supply: purchase orders, receipts, and transfers. `item_ref` is empty
-- when the publisher's event does not carry item identity (documented as a
-- follow-up in the module README).
CREATE TABLE planning_projections_supply (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  source varchar(40) NOT NULL,
  source_id bigint NOT NULL,
  source_number varchar(64) NOT NULL DEFAULT '',
  line_ref varchar(64) NOT NULL,
  item_ref varchar(100) NOT NULL DEFAULT '',
  description varchar(500) NOT NULL DEFAULT '',
  unit varchar(32) NOT NULL DEFAULT '',
  quantity numeric(20, 4) NOT NULL,
  received_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  status varchar(20) NOT NULL,
  revision bigint NOT NULL DEFAULT 0,
  event_id bigint NOT NULL,
  occurred_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_supply_key
    UNIQUE (tenant_id, company_id, source, source_id, line_ref),
  CONSTRAINT planning_projections_supply_quantity CHECK (quantity >= 0),
  CONSTRAINT planning_projections_supply_received CHECK (received_quantity >= 0)
);
CREATE INDEX planning_projections_supply_item_index
  ON planning_projections_supply (tenant_id, company_id, item_ref);

-- A signed stock ledger: on hand is the sum of its rows. movement_ref is the
-- publisher's own movement identity, so a re-delivered event writes nothing.
CREATE TABLE planning_projections_stock (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  movement_ref varchar(100) NOT NULL,
  source varchar(40) NOT NULL,
  item_ref varchar(100) NOT NULL,
  item_id bigint,
  lot_code varchar(120),
  location_code varchar(64),
  movement_kind varchar(40) NOT NULL,
  quantity numeric(20, 4) NOT NULL,
  unit varchar(32) NOT NULL DEFAULT '',
  event_id bigint NOT NULL,
  occurred_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_stock_key UNIQUE (tenant_id, company_id, movement_ref)
);
CREATE INDEX planning_projections_stock_item_index
  ON planning_projections_stock (tenant_id, company_id, item_ref);

-- BOM/formula lines. Factory publishes no formula or routing change event yet
-- (listed as a follow-up), so these stay empty until one exists; PLN-MRP-2
-- reads them.
CREATE TABLE planning_projections_bom (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  parent_item_ref varchar(100) NOT NULL,
  component_item_ref varchar(100) NOT NULL,
  line_number integer NOT NULL,
  quantity numeric(20, 6) NOT NULL,
  unit varchar(32) NOT NULL DEFAULT '',
  revision bigint NOT NULL DEFAULT 0,
  source varchar(40) NOT NULL,
  event_id bigint NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_bom_key
    UNIQUE (tenant_id, company_id, parent_item_ref, line_number),
  CONSTRAINT planning_projections_bom_quantity CHECK (quantity > 0)
);
CREATE INDEX planning_projections_bom_component_index
  ON planning_projections_bom (tenant_id, company_id, component_item_ref);

-- Routing operations, the input to PLN-SEQ-1. Same follow-up as the BOM.
CREATE TABLE planning_projections_routing (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  item_ref varchar(100) NOT NULL,
  operation_number integer NOT NULL,
  operation_name varchar(200) NOT NULL DEFAULT '',
  work_centre_ref varchar(100) NOT NULL DEFAULT '',
  setup_minutes numeric(20, 4) NOT NULL DEFAULT 0,
  run_minutes numeric(20, 4) NOT NULL DEFAULT 0,
  revision bigint NOT NULL DEFAULT 0,
  source varchar(40) NOT NULL,
  event_id bigint NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_projections_routing_key
    UNIQUE (tenant_id, company_id, item_ref, operation_number)
);

-- One row per tenant: the fold's bookkeeping and the last rebuild.
CREATE TABLE planning_projections_state (
  tenant_id bigint PRIMARY KEY,
  last_event_id bigint NOT NULL DEFAULT 0,
  folded_events bigint NOT NULL DEFAULT 0,
  rebuilt_at timestamptz,
  updated_at timestamptz NOT NULL DEFAULT now()
);
