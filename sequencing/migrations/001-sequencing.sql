-- Planning sequencing: finite capacity reservation and attribute-based
-- machine sequencing. Every row carries tenant_id and company_id; a schedule
-- belongs to one company. Tables are additive: later slices add columns and
-- their own tables.

-- Machines (work centres) this company sequences on, with their default
-- daily capacity. Factory publishes no machine event yet, so these are
-- Planning-owned data a planner enters here.
CREATE TABLE planning_sequencing_machines (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  machine_ref varchar(40) NOT NULL,
  name varchar(120) NOT NULL DEFAULT '',
  work_centre_ref varchar(100) NOT NULL DEFAULT '',
  minutes_per_day numeric(12, 2) NOT NULL DEFAULT 480,
  status varchar(20) NOT NULL DEFAULT 'active',
  version bigint NOT NULL DEFAULT 1,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_machines_key
    UNIQUE (tenant_id, company_id, machine_ref),
  CONSTRAINT planning_sequencing_machines_name CHECK (machine_ref <> ''),
  CONSTRAINT planning_sequencing_machines_capacity
    CHECK (minutes_per_day >= 0 AND minutes_per_day <= 10080),
  CONSTRAINT planning_sequencing_machines_status
    CHECK (status IN ('active', 'archived')),
  CONSTRAINT planning_sequencing_machines_version CHECK (version > 0)
);
CREATE INDEX planning_sequencing_machines_company_index
  ON planning_sequencing_machines (tenant_id, company_id, status, machine_ref);

-- One day's capacity for a machine. A missing day uses the machine's default;
-- a row overrides it, and 0 closes the day (a holiday or a maintenance stop).
CREATE TABLE planning_sequencing_machine_calendar (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  machine_id bigint NOT NULL
    REFERENCES planning_sequencing_machines(id) ON DELETE CASCADE,
  calendar_date date NOT NULL,
  available_minutes numeric(12, 2) NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_machine_calendar_key
    UNIQUE (tenant_id, company_id, machine_id, calendar_date),
  CONSTRAINT planning_sequencing_machine_calendar_capacity
    CHECK (available_minutes >= 0 AND available_minutes <= 10080)
);
CREATE INDEX planning_sequencing_machine_calendar_day_index
  ON planning_sequencing_machine_calendar (tenant_id, company_id, calendar_date);

-- Sequence attributes on a planned order (colour, material, width...). They
-- come from Planning's own data because Factory publishes no routing or
-- product-definition event yet; the changeover matrix is keyed by them.
CREATE TABLE planning_sequencing_order_attributes (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  planned_order_id bigint NOT NULL
    REFERENCES planning_mrp_planned_orders(id) ON DELETE CASCADE,
  attribute_code varchar(40) NOT NULL,
  attribute_value varchar(100) NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_order_attributes_key
    UNIQUE (tenant_id, company_id, planned_order_id, attribute_code),
  CONSTRAINT planning_sequencing_order_attributes_code
    CHECK (attribute_code <> '' AND attribute_value <> '')
);
CREATE INDEX planning_sequencing_order_attributes_order_index
  ON planning_sequencing_order_attributes (tenant_id, company_id, planned_order_id);

-- Changeover minutes from one attribute value to another. A missing pair is no
-- changeover. A planner sets these; the sequencing engine reads them.
CREATE TABLE planning_sequencing_changeovers (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  attribute_code varchar(40) NOT NULL,
  from_value varchar(100) NOT NULL,
  to_value varchar(100) NOT NULL,
  minutes numeric(12, 2) NOT NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_changeovers_key
    UNIQUE (tenant_id, company_id, attribute_code, from_value, to_value),
  CONSTRAINT planning_sequencing_changeovers_names
    CHECK (attribute_code <> '' AND from_value <> '' AND to_value <> ''),
  CONSTRAINT planning_sequencing_changeovers_minutes
    CHECK (minutes >= 0 AND minutes <= 10080)
);
CREATE INDEX planning_sequencing_changeovers_company_index
  ON planning_sequencing_changeovers (tenant_id, company_id, attribute_code);

-- One recorded sequencing run over an MRP run. It keeps the settings it used
-- as JSON, so the same inputs give the same schedule again, and its jobs are
-- the result. Schedules are never edited except for a job's firm state.
CREATE TABLE planning_sequencing_schedules (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  schedule_number varchar(40) NOT NULL DEFAULT '',
  mrp_run_id bigint NOT NULL
    REFERENCES planning_mrp_runs(id) ON DELETE CASCADE,
  as_of date NOT NULL,
  horizon_days integer NOT NULL,
  input jsonb NOT NULL,
  jobs integer NOT NULL DEFAULT 0,
  unscheduled integer NOT NULL DEFAULT 0,
  changeover_minutes numeric(24, 6) NOT NULL DEFAULT 0,
  days jsonb NOT NULL DEFAULT '[]'::jsonb,
  created_by bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_schedules_number
    UNIQUE (tenant_id, schedule_number),
  CONSTRAINT planning_sequencing_schedules_horizon
    CHECK (horizon_days >= 1 AND horizon_days <= 365),
  CONSTRAINT planning_sequencing_schedules_counts
    CHECK (jobs >= 0 AND unscheduled >= 0 AND changeover_minutes >= 0)
);
CREATE INDEX planning_sequencing_schedules_company_index
  ON planning_sequencing_schedules (tenant_id, company_id, id DESC);

-- One planned order operation in a schedule: placed on a machine and day, or
-- unscheduled with the reason it could not be placed. It is never dropped:
-- every job the run read is one row here.
-- firm_state is the capacity reservation: a firmed job keeps its machine and
-- day in later runs, and only one schedule may hold it firmed at a time.
CREATE TABLE planning_sequencing_jobs (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  schedule_id bigint NOT NULL
    REFERENCES planning_sequencing_schedules(id) ON DELETE CASCADE,
  machine_id bigint REFERENCES planning_sequencing_machines(id) ON DELETE SET NULL,
  machine_ref varchar(40) NOT NULL DEFAULT '',
  planned_order_id bigint NOT NULL
    REFERENCES planning_mrp_planned_orders(id) ON DELETE CASCADE,
  order_number varchar(40) NOT NULL,
  item_ref varchar(100) NOT NULL,
  operation_number integer NOT NULL DEFAULT 1,
  sequence_day date,
  position integer,
  minutes numeric(12, 2) NOT NULL DEFAULT 0,
  changeover_minutes numeric(12, 2) NOT NULL DEFAULT 0,
  attributes varchar(500) NOT NULL DEFAULT '',
  status varchar(20) NOT NULL DEFAULT 'scheduled',
  firm_state varchar(20) NOT NULL DEFAULT 'unfirmed',
  reason varchar(40) NOT NULL DEFAULT '',
  detail varchar(500) NOT NULL DEFAULT '',
  version bigint NOT NULL DEFAULT 1,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT planning_sequencing_jobs_key
    UNIQUE (tenant_id, schedule_id, planned_order_id, operation_number),
  CONSTRAINT planning_sequencing_jobs_status
    CHECK (status IN ('scheduled', 'unscheduled')),
  CONSTRAINT planning_sequencing_jobs_firm
    CHECK (firm_state IN ('unfirmed', 'firmed')),
  CONSTRAINT planning_sequencing_jobs_placement CHECK (
    (status = 'scheduled' AND sequence_day IS NOT NULL AND position IS NOT NULL
      AND minutes > 0 AND reason = '')
    OR (status = 'unscheduled' AND sequence_day IS NULL AND position IS NULL
      AND firm_state = 'unfirmed' AND reason <> '')),
  CONSTRAINT planning_sequencing_jobs_minutes
    CHECK (minutes >= 0 AND changeover_minutes >= 0),
  CONSTRAINT planning_sequencing_jobs_version CHECK (version > 0)
);
CREATE INDEX planning_sequencing_jobs_schedule_index
  ON planning_sequencing_jobs (tenant_id, company_id, schedule_id, machine_ref,
    sequence_day, position, id);
CREATE INDEX planning_sequencing_jobs_unscheduled_index
  ON planning_sequencing_jobs (tenant_id, company_id, schedule_id)
  WHERE status = 'unscheduled';
-- A capacity reservation is held by at most one schedule at a time.
CREATE UNIQUE INDEX planning_sequencing_jobs_firm_key
  ON planning_sequencing_jobs (tenant_id, company_id, planned_order_id, operation_number)
  WHERE firm_state = 'firmed';
