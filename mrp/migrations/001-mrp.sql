-- Planning MRP: the recorded runs, their result lines, the planned orders a
-- person firms or cancels, and the per-item planning policy the engine reads.
-- Every row carries tenant_id and company_id; a run belongs to one company.
-- Tables are additive: later slices add columns and their own tables.

-- Per-item planning policy. A missing row means the run's defaults: source
-- auto (make when the item has a BOM, otherwise buy), no lead time, lot for
-- lot, no minimum and no safety stock.
CREATE TABLE planning_mrp_policies (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  item_ref varchar(100) NOT NULL,
  source varchar(20) NOT NULL DEFAULT 'auto',
  lead_time_days integer NOT NULL DEFAULT 0,
  lot_size numeric(20, 4) NOT NULL DEFAULT 0,
  minimum_order_quantity numeric(20, 4) NOT NULL DEFAULT 0,
  safety_stock numeric(20, 4) NOT NULL DEFAULT 0,
  from_company_id bigint,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_mrp_policies_key UNIQUE (tenant_id, company_id, item_ref),
  CONSTRAINT planning_mrp_policies_source
    CHECK (source IN ('auto', 'make', 'buy', 'transfer')),
  CONSTRAINT planning_mrp_policies_transfer
    CHECK (source <> 'transfer' OR from_company_id IS NOT NULL),
  CONSTRAINT planning_mrp_policies_numbers CHECK (
    lead_time_days >= 0 AND lead_time_days <= 3650
    AND lot_size >= 0 AND minimum_order_quantity >= 0 AND safety_stock >= 0)
);
CREATE INDEX planning_mrp_policies_company_index
  ON planning_mrp_policies (tenant_id, company_id, item_ref);

-- One recorded planning run: the inputs it was given (kept as JSON so the same
-- run can be repeated), the horizon and its counts. Runs are never edited.
CREATE TABLE planning_mrp_runs (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  run_number varchar(40) NOT NULL DEFAULT '',
  as_of date NOT NULL,
  horizon_days integer NOT NULL,
  item_filter varchar(100) NOT NULL DEFAULT '',
  input jsonb NOT NULL,
  items integer NOT NULL DEFAULT 0,
  planned_orders integer NOT NULL DEFAULT 0,
  messages integer NOT NULL DEFAULT 0,
  created_by bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_mrp_runs_number UNIQUE (tenant_id, run_number),
  CONSTRAINT planning_mrp_runs_horizon CHECK (horizon_days >= 0 AND horizon_days <= 3650),
  CONSTRAINT planning_mrp_runs_counts CHECK (items >= 0 AND planned_orders >= 0 AND messages >= 0)
);
CREATE INDEX planning_mrp_runs_company_index
  ON planning_mrp_runs (tenant_id, company_id, id DESC);

-- One item's calculation in a run: what it needed, what was available, and
-- what was planned. Kept even when nothing was planned, so the netting is
-- readable afterwards.
CREATE TABLE planning_mrp_run_lines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  run_id bigint NOT NULL REFERENCES planning_mrp_runs(id) ON DELETE CASCADE,
  level integer NOT NULL,
  item_ref varchar(100) NOT NULL,
  source varchar(20) NOT NULL,
  gross_quantity numeric(20, 4) NOT NULL,
  on_hand_quantity numeric(20, 4) NOT NULL,
  supply_quantity numeric(20, 4) NOT NULL,
  safety_stock numeric(20, 4) NOT NULL,
  net_quantity numeric(20, 4) NOT NULL,
  planned_quantity numeric(20, 4) NOT NULL,
  need_date date,
  start_date date,
  lead_time_days integer,
  CONSTRAINT planning_mrp_run_lines_key UNIQUE (tenant_id, run_id, item_ref),
  CONSTRAINT planning_mrp_run_lines_level CHECK (level >= 0),
  CONSTRAINT planning_mrp_run_lines_quantities CHECK (
    gross_quantity >= 0 AND net_quantity >= 0 AND planned_quantity >= 0)
);
CREATE INDEX planning_mrp_run_lines_run_index
  ON planning_mrp_run_lines (tenant_id, run_id, level, item_ref);

-- What a run could not do or had to cut: a missing BOM, a BOM cycle, a limit.
CREATE TABLE planning_mrp_messages (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  run_id bigint NOT NULL REFERENCES planning_mrp_runs(id) ON DELETE CASCADE,
  level integer NOT NULL,
  item_ref varchar(100) NOT NULL DEFAULT '',
  kind varchar(40) NOT NULL,
  message varchar(1000) NOT NULL,
  CONSTRAINT planning_mrp_messages_level CHECK (level >= 0)
);
CREATE INDEX planning_mrp_messages_run_index
  ON planning_mrp_messages (tenant_id, run_id, id);

-- The orders a run proposes. A person firms one (it becomes a real order in
-- the owning Domain through its port or Planning's event) or cancels it.
-- Version guards both actions against a stale page.
CREATE TABLE planning_mrp_planned_orders (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  run_id bigint NOT NULL REFERENCES planning_mrp_runs(id) ON DELETE CASCADE,
  order_number varchar(40) NOT NULL,
  item_ref varchar(100) NOT NULL,
  order_kind varchar(20) NOT NULL,
  quantity numeric(20, 4) NOT NULL,
  need_date date NOT NULL,
  start_date date NOT NULL,
  lead_time_days integer NOT NULL DEFAULT 0,
  from_company_id bigint,
  status varchar(20) NOT NULL DEFAULT 'planned',
  firmed_via varchar(20),
  released_ref varchar(120),
  version bigint NOT NULL DEFAULT 1,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_mrp_planned_orders_number
    UNIQUE (tenant_id, company_id, order_number),
  CONSTRAINT planning_mrp_planned_orders_kind
    CHECK (order_kind IN ('batch', 'purchase', 'transfer')),
  CONSTRAINT planning_mrp_planned_orders_status
    CHECK (status IN ('planned', 'firmed', 'cancelled')),
  CONSTRAINT planning_mrp_planned_orders_via
    CHECK (firmed_via IS NULL OR firmed_via IN ('port', 'event')),
  CONSTRAINT planning_mrp_planned_orders_quantity CHECK (quantity > 0),
  CONSTRAINT planning_mrp_planned_orders_version CHECK (version > 0)
);
CREATE INDEX planning_mrp_planned_orders_run_index
  ON planning_mrp_planned_orders (tenant_id, company_id, run_id, id);
CREATE INDEX planning_mrp_planned_orders_status_index
  ON planning_mrp_planned_orders (tenant_id, company_id, status, id);
