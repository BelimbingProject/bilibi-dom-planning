//! End-to-end walkthrough for Planning sequencing.
//!
//! It proves finite capacity reservation and attribute-based sequencing twice:
//!
//! - **composed**: the whole Planning Domain (projections, MRP and sequencing)
//!   mounted in the Platform. It signs in a first-time planner, gives them a
//!   desk, sets machines, calendar days, sequence attributes and the changeover
//!   matrix through the real agent contract, sequences an MRP run, reads the
//!   schedule back, firms and unfirms a job, refuses a view-only planner and
//!   another company's schedule, and renders the pages.
//! - **isolated**: the pure engine over a hand-built snapshot, checking the
//!   same capacity, changeover and overflow results without a database.
//!
//! `BILIBI_ENV=development DATABASE_URL=postgres://… cargo run -p bilibi-planning-sequencing-walkthrough`
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::{
    grants::Grants,
    roles::{Query as RoleQuery, Sort as RoleSort},
};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_planning_sequencing::{
    sequence, Attributes, Changeovers, Job, Machine, Reservation, Snapshot,
};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, str::FromStr};
use tokio_postgres::Transaction;

mod pages;
use pages::{render_schedule, render_schedules};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const OTHER_COMPANY: i64 = 2;
const MANAGER: i64 = 1;
const ADMIN: i64 = 4;
const CORE_ADMIN: i64 = 6;
const PLANNER: i64 = 2;
const VIEWER: i64 = 3;
const AS_OF: &str = "2026-11-06";
const DAY_TWO: &str = "2026-11-07";
const HORIZON: i64 = 2;
const COAT: &str = "WC-COAT";
const MACHINE: &str = "MC-01";
const MACHINE_TWO: &str = "MC-02";
const CAPACITY: &str = "300";
const RED: &str = "FG-RED";
const BLUE_A: &str = "FG-BLUE-A";
const BLUE_B: &str = "FG-BLUE-B";
const BIG: &str = "FG-BIG";

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "planning-sequencing-walkthrough".into(),
            })
        })
    }
}

fn check(ok: bool, message: &str) -> Result<()> {
    if !ok {
        eprintln!("FAIL: {message}");
        return Err(Error::Invalid);
    }
    println!("ok: {message}");
    Ok(())
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).expect("fixture decimal")
}

fn date(text: &str) -> Date {
    text.parse().expect("fixture date")
}

async fn write(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    plans
        .commit(
            db,
            scope,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
        .map(|result| result["results"][0]["result"]["result"].clone())
        .map_err(|error| {
            eprintln!("operation {key} failed: {error:?}");
            Error::Invalid
        })
}

async fn read(
    db: &mut Db,
    registry: &Registry,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    registry
        .read(db, scope, key, &input)
        .await
        .map(|answer| answer["result"].clone())
        .map_err(|error| {
            eprintln!("read {key} failed: {error:?}");
            Error::Invalid
        })
}

async fn login(db: &mut Db, auth: &Authentication, user: i64) -> Result<Scope> {
    let client = db.get().await?;
    let scope = auth
        .authenticate(&**client, TENANT, user, "walkthrough".into())
        .await?;
    db.release();
    Ok(scope)
}

async fn grant_role(
    grants: &Grants,
    db: &mut Db,
    actor: &Scope,
    user: i64,
    code: &str,
) -> Result<()> {
    let roles = {
        let client = db.get().await?;
        bilibi_authz::roles::list(
            &**client,
            actor,
            &[],
            &RoleQuery {
                search: String::new(),
                sort: RoleSort::Name,
                descending: false,
                page: 1,
                page_size: 100,
            },
        )
        .await?
    };
    db.release();
    let role = roles
        .entries
        .iter()
        .find(|role| role.code.as_deref() == Some(code))
        .ok_or(Error::NotFound)?
        .id;
    grants.assign_role(db, actor, user, role, true).await?;
    Ok(())
}

async fn ensure_desk(
    db: &mut Db,
    plans: &Plans,
    services: &Services,
    auth: &Authentication,
    operator: &Scope,
    user: i64,
) -> Result<Scope> {
    let mut scope = login(db, auth, user).await?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let person = if let Some(person) = scope.actor().person() {
        person
    } else {
        let created = write(
            db,
            plans,
            operator,
            "core.person.create",
            json!({"name": format!("Sequencing walkthrough member {user}"), "kind": "human"}),
        )
        .await?;
        let person = bilibi_person::PersonId::new(created["id"].as_i64().ok_or(Error::Invalid)?)
            .map_err(|_| Error::Invalid)?;
        users
            .link_person(db, operator, user, person)
            .await
            .map_err(|_| Error::Invalid)?;
        person
    };
    if scope.current_company().is_none() {
        users
            .set_desk(db, operator, COMPANY, person.get(), true)
            .await?;
        scope = login(db, auth, user).await?;
    }
    Ok(scope)
}

/// The projection inputs the MRP run reads: independent demand per item and
/// one routing operation per item. Factory publishes no routing event yet, so
/// the routing rows stand in for it, as the MRP walkthrough's BOM rows do.
async fn arrange(
    checking: &bilibi_walkthrough_fixture::Checking,
    items: &[(&str, &str, &str, &str)],
) -> Result<()> {
    for (index, (item, demand, setup, run)) in items.iter().enumerate() {
        let source_id = 9100 + index as i64;
        checking
            .execute(
                "INSERT INTO planning_projections_demand \
                 (tenant_id,company_id,source,source_id,source_number,line_number,item_ref,item_id, \
                  description,unit,quantity,status,revision,event_id,occurred_at,updated_at) \
                 VALUES($1,$2,'sales_order',$3,$4,1,$5,101,'Fixture item','pcs',$6::text::numeric, \
                        'confirmed',1,1,now(),now())",
                &[&TENANT, &COMPANY, &source_id, &source_id.to_string(), item, demand],
            )
            .await?;
        checking
            .execute(
                "INSERT INTO planning_projections_routing \
                 (tenant_id,company_id,item_ref,operation_number,operation_name,work_centre_ref, \
                  setup_minutes,run_minutes,revision,source,event_id,updated_at) \
                 VALUES($1,$2,$3,10,'Coating',$4,$5::text::numeric,$6::text::numeric,1, \
                        'factory_routing',1,now())",
                &[&TENANT, &COMPANY, item, &COAT, setup, run],
            )
            .await?;
    }
    Ok(())
}

async fn set_policies(db: &mut Db, plans: &Plans, planner: &Scope, items: &[&str]) -> Result<()> {
    for item in items {
        write(
            db,
            plans,
            planner,
            "planning.mrp.policy.set",
            json!({"company_id": COMPANY, "item_ref": item, "source": "make",
                "lead_time_days": 0, "lot_size": "0", "minimum_order_quantity": "0",
                "safety_stock": "0"}),
        )
        .await?;
    }
    Ok(())
}

fn order<'a>(orders: &'a [Value], item: &str) -> &'a Value {
    orders
        .iter()
        .find(|order| order["item_ref"].as_str() == Some(item))
        .expect("planned order")
}

fn job<'a>(jobs: &'a [Value], order_number: &str) -> &'a Value {
    jobs.iter()
        .find(|job| job["order_number"].as_str() == Some(order_number))
        .expect("sequenced job")
}

fn minutes(value: &Value, field: &str) -> Decimal {
    decimal(value[field].as_str().unwrap_or("0"))
}

pub async fn run(url: &str) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let pool = bilibi_database_pool::pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_web::verify_composition(db).await?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;

    let mut services = Services::default();
    services.provide(
        "bootstrap.independent",
        std::sync::Arc::new(pool.independent()),
    )?;
    services.provide(
        "bootstrap.background",
        std::sync::Arc::new(pool.background()),
    )?;
    services.provide(
        bilibi_database::NOTIFICATIONS,
        std::sync::Arc::new(pool.notifications()),
    )?;
    services.provide(
        "bootstrap.composition",
        std::sync::Arc::new(bilibi_web::composition()),
    )?;
    services.install(&modules)?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let sequencing_pages = services
        .get::<bilibi_ui::page::PageService<Scope, Error>>(bilibi_planning_sequencing::PAGES)?;
    let checking = bilibi_walkthrough_fixture::checking().await?;

    let operator = login(db, &auth, CORE_ADMIN).await?;
    let admin = ensure_desk(db, &plans, &services, &auth, &operator, ADMIN).await?;
    grant_role(&grants, db, &admin, MANAGER, "tenant_owner").await?;
    grant_role(&grants, db, &admin, PLANNER, "staff").await?;
    let planner = ensure_desk(db, &plans, &services, &auth, &operator, PLANNER).await?;

    println!("mode: composed");
    let items = [
        (RED, "10", "20", "80"),
        (BLUE_A, "6", "0", "90"),
        (BLUE_B, "6", "0", "90"),
        (BIG, "4", "0", "150"),
    ];
    arrange(&checking, &items).await?;
    set_policies(db, &plans, &planner, &[RED, BLUE_A, BLUE_B, BIG]).await?;
    let run = write(
        db,
        &plans,
        &planner,
        "planning.mrp.run.create",
        json!({"company_id": COMPANY, "as_of": AS_OF, "horizon_days": 30,
            "item_filter": "", "default_lead_time_days": 0, "default_lot_size": "0",
            "default_minimum_order_quantity": "0", "default_safety_stock": "0"}),
    )
    .await?;
    let run_id = run["run_id"].as_i64().ok_or(Error::Invalid)?;
    let run_detail = read(
        db,
        &registry,
        &planner,
        "planning.mrp.run.get",
        json!({"company_id": COMPANY, "run_id": run_id}),
    )
    .await?;
    let orders = run_detail["orders"]
        .as_array()
        .ok_or(Error::Invalid)?
        .clone();
    check(
        orders.len() == 4,
        "MRP planned one order for each of the four items",
    )?;
    let order_id = |item: &str| order(&orders, item)["id"].as_i64().unwrap_or_default();

    // Machines, calendar, attributes and the matrix go through the same
    // contracts the page and agents call.
    write(
        db,
        &plans,
        &planner,
        "planning.sequencing.machine.set",
        json!({"company_id": COMPANY, "machine_ref": MACHINE, "name": "Coating line",
            "work_centre_ref": COAT, "minutes_per_day": CAPACITY}),
    )
    .await?;
    write(
        db,
        &plans,
        &planner,
        "planning.sequencing.calendar.set",
        json!({"company_id": COMPANY, "machine_ref": MACHINE, "calendar_date": DAY_TWO,
            "available_minutes": "0"}),
    )
    .await?;
    for (item, colour) in [
        (RED, "Red"),
        (BLUE_A, "Blue"),
        (BLUE_B, "Blue"),
        (BIG, "Blue"),
    ] {
        write(
            db,
            &plans,
            &planner,
            "planning.sequencing.attribute.set",
            json!({"company_id": COMPANY, "planned_order_id": order_id(item),
                "attribute_code": "colour", "attribute_value": colour}),
        )
        .await?;
    }
    for (from, to, cost) in [("Red", "Blue", "60"), ("Blue", "Red", "10")] {
        write(
            db,
            &plans,
            &planner,
            "planning.sequencing.changeover.set",
            json!({"company_id": COMPANY, "attribute_code": "colour", "from_value": from,
                "to_value": to, "minutes": cost}),
        )
        .await?;
    }

    let schedule = write(
        db,
        &plans,
        &planner,
        "planning.sequencing.schedule.create",
        json!({"company_id": COMPANY, "mrp_run_id": run_id, "as_of": AS_OF,
            "horizon_days": HORIZON}),
    )
    .await?;
    let schedule_id = schedule["schedule_id"].as_i64().ok_or(Error::Invalid)?;
    let detail = read(
        db,
        &registry,
        &planner,
        "planning.sequencing.schedule.get",
        json!({"company_id": COMPANY, "schedule_id": schedule_id}),
    )
    .await?;
    let jobs = detail["jobs"].as_array().ok_or(Error::Invalid)?.clone();
    let unscheduled = detail["unscheduled"]
        .as_array()
        .ok_or(Error::Invalid)?
        .clone();

    check(
        jobs.len() == 3,
        "three jobs fit the first day: every job the day's 300 minutes can hold",
    )?;
    let day_one: Vec<&Value> = jobs
        .iter()
        .filter(|job| job["sequence_day"].as_str() == Some(AS_OF))
        .collect();
    check(
        day_one.len() == 3,
        "all three placed jobs are on the first day",
    )?;
    let changeovers: Decimal = day_one
        .iter()
        .map(|job| minutes(job, "changeover_minutes"))
        .sum();
    check(
        changeovers == decimal("10"),
        "the day is ordered Blue, Blue, Red for 10 changeover minutes; Red first would cost 60",
    )?;
    check(
        day_one[0]["attributes"]
            .as_str()
            .unwrap_or("")
            .contains("Blue"),
        "the blue jobs run before the red one: the cheaper changeover comes first",
    )?;
    let mut by_day: BTreeMap<String, Decimal> = BTreeMap::new();
    for job in &jobs {
        let day = job["sequence_day"].as_str().unwrap_or_default().to_owned();
        *by_day.entry(day).or_default() +=
            minutes(job, "minutes") + minutes(job, "changeover_minutes");
    }
    check(
        by_day.values().all(|used| *used <= decimal(CAPACITY)),
        "no machine and day is scheduled past its capacity, changeover included",
    )?;
    check(
        unscheduled.len() == 1
            && unscheduled[0]["order_number"].as_str()
                == Some(order(&orders, BIG)["order_number"].as_str().unwrap_or(""))
            && unscheduled[0]["reason"].as_str() == Some("capacity"),
        "the big order overflows the closed second day and is reported unscheduled with its reason",
    )?;
    check(
        jobs.len() + unscheduled.len() == orders.len(),
        "every planned order is either placed or reported: none is silently dropped",
    )?;

    let red_job = job(
        &jobs,
        order(&orders, RED)["order_number"].as_str().unwrap_or(""),
    );
    write(
        db,
        &plans,
        &planner,
        "planning.sequencing.job.firm",
        json!({"company_id": COMPANY, "job_id": red_job["id"], "version": red_job["version"]}),
    )
    .await?;
    let second = write(
        db,
        &plans,
        &planner,
        "planning.sequencing.schedule.create",
        json!({"company_id": COMPANY, "mrp_run_id": run_id, "as_of": AS_OF,
            "horizon_days": HORIZON}),
    )
    .await?;
    let second_id = second["schedule_id"].as_i64().ok_or(Error::Invalid)?;
    let second_detail = read(
        db,
        &registry,
        &planner,
        "planning.sequencing.schedule.get",
        json!({"company_id": COMPANY, "schedule_id": second_id}),
    )
    .await?;
    let second_jobs = second_detail["jobs"]
        .as_array()
        .ok_or(Error::Invalid)?
        .clone();
    let reserved = job(
        &second_jobs,
        order(&orders, RED)["order_number"].as_str().unwrap_or(""),
    );
    check(
        reserved["firm_state"].as_str() == Some("firmed")
            && reserved["sequence_day"].as_str() == Some(AS_OF),
        "a firmed job keeps its machine and day in the next schedule",
    )?;

    // A firmed job outside the new horizon is reported, never sequenced again.
    let third = write(
        db,
        &plans,
        &planner,
        "planning.sequencing.schedule.create",
        json!({"company_id": COMPANY, "mrp_run_id": run_id, "as_of": DAY_TWO,
            "horizon_days": 1}),
    )
    .await?;
    let third_id = third["schedule_id"].as_i64().ok_or(Error::Invalid)?;
    let third_detail = read(
        db,
        &registry,
        &planner,
        "planning.sequencing.schedule.get",
        json!({"company_id": COMPANY, "schedule_id": third_id}),
    )
    .await?;
    let third_jobs = third_detail["jobs"].as_array().ok_or(Error::Invalid)?;
    let third_unscheduled = third_detail["unscheduled"]
        .as_array()
        .ok_or(Error::Invalid)?;
    let red_number = order(&orders, RED)["order_number"].as_str().unwrap_or("");
    let firmed_elsewhere = third_unscheduled.iter().find(|job| {
        job["order_number"].as_str() == Some(red_number)
            && job["reason"].as_str() == Some("firmed_elsewhere")
    });
    check(
        firmed_elsewhere.is_some_and(|job| {
            let detail = job["detail"].as_str().unwrap_or("");
            detail.contains(MACHINE) && detail.contains(AS_OF)
        }),
        "a firmed job outside the horizon is reported firmed elsewhere with its machine and day",
    )?;
    check(
        !third_jobs
            .iter()
            .any(|job| job["order_number"].as_str() == Some(red_number)),
        "a firmed job elsewhere is not an open job in the new schedule",
    )?;

    write(
        db,
        &plans,
        &planner,
        "planning.sequencing.job.unfirm",
        json!({"company_id": COMPANY, "job_id": reserved["id"], "version": reserved["version"]}),
    )
    .await?;

    // A view-only planner may read but not firm.
    checking
        .execute(
            "INSERT INTO role_capabilities(tenant_id,role_id,capability) VALUES($1,2,$2) \
             ON CONFLICT DO NOTHING",
            &[&TENANT, &"planning.sequencing.view"],
        )
        .await?;
    checking
        .execute(
            "INSERT INTO principal_roles(tenant_id,user_id,role_id) VALUES($1,$2,2) \
             ON CONFLICT DO NOTHING",
            &[&TENANT, &VIEWER],
        )
        .await?;
    let viewer = ensure_desk(db, &plans, &services, &auth, &operator, VIEWER).await?;
    let blue_job = second_jobs
        .iter()
        .find(|job| {
            job["status"].as_str() == Some("scheduled")
                && job["firm_state"].as_str() == Some("unfirmed")
        })
        .cloned()
        .ok_or(Error::Invalid)?;
    let refused = write(
        db,
        &plans,
        &viewer,
        "planning.sequencing.job.firm",
        json!({"company_id": COMPANY, "job_id": blue_job["id"], "version": blue_job["version"]}),
    )
    .await;
    check(
        refused.is_err(),
        "a planner with only planning.sequencing.view cannot firm a job",
    )?;

    // Another company's schedule is not this planner's to read or firm.
    let other_schedule: i64 = checking
        .query_one(
            "INSERT INTO planning_sequencing_schedules \
             (tenant_id,company_id,schedule_number,mrp_run_id,as_of,horizon_days,input) \
             VALUES($1,$2,'SEQ-OTHER',$3,$4::text::date,1,'{}') RETURNING id",
            &[&TENANT, &OTHER_COMPANY, &run_id, &AS_OF],
        )
        .await?
        .get(0);
    let other_job: i64 = checking
        .query_one(
            "INSERT INTO planning_sequencing_jobs \
             (tenant_id,company_id,schedule_id,planned_order_id,order_number,item_ref, \
              operation_number,sequence_day,position,minutes,status,firm_state) \
             VALUES($1,$2,$3,$4,'PL-OTHER',$5,1,$6::text::date,1,60,'scheduled','unfirmed') \
             RETURNING id",
            &[
                &TENANT,
                &OTHER_COMPANY,
                &other_schedule,
                &order_id(BLUE_B),
                &BLUE_B,
                &AS_OF,
            ],
        )
        .await?
        .get(0);
    let other_read = registry
        .read(
            db,
            &planner,
            "planning.sequencing.schedule.get",
            &json!({"company_id": OTHER_COMPANY, "schedule_id": other_schedule}),
        )
        .await;
    check(
        other_read.is_err(),
        "another company's schedule cannot be read",
    )?;
    let other_firm = write(
        db,
        &plans,
        &planner,
        "planning.sequencing.job.firm",
        json!({"company_id": OTHER_COMPANY, "job_id": other_job, "version": 1}),
    )
    .await;
    check(
        other_firm.is_err(),
        "another company's job cannot be firmed",
    )?;

    let mut pinned = chain_snapshot.clone();
    let mut firm = Reservation {
        planned_order_id: 9,
        operation_number: 20,
        machine_ref: "MC-B".into(),
        ..Reservation::default()
    };
    firm.day = date(DAY_TWO);
    pinned.reserved.push(firm);
    let across = sequence(&pinned);
    check(
        across.scheduled() == 2 && across.placements().all(|p| p.day == date(DAY_TWO)),
        "isolated: operation 10 can use another machine on the day of firmed operation 20",
    )?;
    pinned.reserved[0].machine_ref = "MC-A".into();
    pinned.jobs[1] = chain_job(20, "MC-A", "WC-A", "50");
    let together = sequence(&pinned);
    check(
        together
            .placements()
            .map(|p| (p.operation_number, p.position, p.reserved))
            .eq([(10, 1, false), (20, 2, true)])
            && !together.days[0].over_capacity,
        "isolated: the predecessor comes before the firm on a shared machine",
    )?;
    pinned.horizon_days = 3;
    let calendar = &mut pinned
        .machines
        .get_mut("MC-A")
        .ok_or(Error::Invalid)?
        .calendar;
    calendar.insert(date(DAY_TWO), decimal("100"));
    calendar.insert(
        bilibi_planning_sequencing::add_days(date(DAY_TWO), 1),
        decimal("200"),
    );
    let too_late = sequence(&pinned);
    check(
        too_late
            .unscheduled
            .iter()
            .any(|job| job.operation_number == 10 && job.reason == "precedence"),
        "isolated: a predecessor cannot run after the firm day",
    )?;

    // Two machines cover one work centre: both receive work, neither is over.
    write(
        db,
        &plans,
        &planner,
        "planning.sequencing.machine.set",
        json!({"company_id": COMPANY, "machine_ref": MACHINE_TWO, "name": "Coating line two",
            "work_centre_ref": COAT, "minutes_per_day": CAPACITY}),
    )
    .await?;
    let shared = write(
        db,
        &plans,
        &planner,
        "planning.sequencing.schedule.create",
        json!({"company_id": COMPANY, "mrp_run_id": run_id, "as_of": AS_OF,
            "horizon_days": HORIZON}),
    )
    .await?;
    let shared_id = shared["schedule_id"].as_i64().ok_or(Error::Invalid)?;
    let shared_detail = read(
        db,
        &registry,
        &planner,
        "planning.sequencing.schedule.get",
        json!({"company_id": COMPANY, "schedule_id": shared_id}),
    )
    .await?;
    let shared_jobs = shared_detail["jobs"].as_array().ok_or(Error::Invalid)?;
    check(
        shared_jobs
            .iter()
            .any(|job| job["machine_ref"].as_str() == Some(MACHINE))
            && shared_jobs
                .iter()
                .any(|job| job["machine_ref"].as_str() == Some(MACHINE_TWO)),
        "two machines covering one work centre both receive work",
    )?;
    let mut used: BTreeMap<(String, String), Decimal> = BTreeMap::new();
    for job in shared_jobs {
        *used
            .entry((
                job["machine_ref"].as_str().unwrap_or("").to_owned(),
                job["sequence_day"].as_str().unwrap_or("").to_owned(),
            ))
            .or_default() += minutes(job, "minutes") + minutes(job, "changeover_minutes");
    }
    check(
        used.values().all(|used| *used <= decimal(CAPACITY)),
        "neither machine is scheduled past its capacity",
    )?;

    // The pages, rendered exactly as the web host calls them. The fixture's
    // own unit lets its connection go first: one unit of work at a time.
    db.release();
    let mut page_db = pool.open();
    let schedules_html = render_schedules(&mut page_db, &sequencing_pages, &planner).await?;
    drop(page_db);
    check(
        schedules_html.contains(MACHINE),
        "the schedules page lists the machine and its sequence settings",
    )?;
    let mut page_db = pool.open();
    let schedule_html =
        render_schedule(&mut page_db, &sequencing_pages, &planner, schedule_id).await?;
    drop(page_db);
    check(
        schedule_html.contains("Unscheduled")
            && schedule_html.contains("Firm this job")
            && schedule_html.contains("No capacity"),
        "the schedule page shows the machine's jobs, the firm action and the unscheduled reason",
    )?;

    isolated()?;
    println!("walkthrough complete");
    Ok(())
}

/// The engine alone, on the same facts without a database.
fn isolated() -> Result<()> {
    println!("mode: isolated");
    let mut machines = BTreeMap::new();
    machines.insert(
        MACHINE.to_owned(),
        Machine {
            id: 1,
            machine_ref: MACHINE.to_owned(),
            work_centre_ref: COAT.to_owned(),
            minutes_per_day: decimal(CAPACITY),
            calendar: BTreeMap::from([(date(DAY_TWO), Decimal::ZERO)]),
        },
    );
    let job = |order: &str, item: &str, minutes: &str, colour: &str, reason: &'static str| Job {
        planned_order_id: order.trim_start_matches('P').parse().unwrap_or(1),
        operation_number: 1,
        order_number: order.to_owned(),
        item_ref: item.to_owned(),
        machine_ref: if reason.is_empty() {
            MACHINE.to_owned()
        } else {
            String::new()
        },
        work_centre_ref: String::new(),
        minutes: decimal(minutes),
        need_date: date(AS_OF),
        attributes: Attributes::from([("colour".to_owned(), colour.to_owned())]),
        reason,
    };
    let mut changeovers = Changeovers::new();
    changeovers.insert(
        ("colour".into(), "Red".into(), "Blue".into()),
        decimal("60"),
    );
    changeovers.insert(
        ("colour".into(), "Blue".into(), "Red".into()),
        decimal("10"),
    );
    let snapshot = Snapshot {
        as_of: date(AS_OF),
        horizon_days: 2,
        machines,
        jobs: vec![
            job("P1", RED, "100", "Red", ""),
            job("P2", BLUE_A, "90", "Blue", ""),
            job("P3", BLUE_B, "90", "Blue", ""),
            job("P4", BIG, "150", "Blue", ""),
            job("P5", "FG-NOROUTE", "0", "Blue", "no_routing"),
        ],
        reserved: Vec::<Reservation>::new(),
        changeovers,
    };
    let schedule = sequence(&snapshot);
    check(
        schedule.days.first().map(|day| day.placements.len()) == Some(3),
        "isolated: three jobs fit the first day",
    )?;
    let first_day = schedule.days.first().ok_or(Error::Invalid)?;
    check(
        first_day.changeover_minutes == decimal("10"),
        "isolated: the first day is ordered for 10 changeover minutes, the minimum",
    )?;
    check(
        first_day.placements[0]
            .attributes
            .get("colour")
            .map(String::as_str)
            == Some("Blue"),
        "isolated: the blue job runs first",
    )?;
    check(
        schedule
            .days
            .iter()
            .all(|day| day.over_capacity || day.minutes + day.changeover_minutes <= day.capacity),
        "isolated: no day exceeds its capacity",
    )?;
    check(
        schedule
            .unscheduled
            .iter()
            .any(|job| job.item_ref == BIG && job.reason == "capacity"),
        "isolated: the big job overflows and is reported",
    )?;
    check(
        schedule
            .unscheduled
            .iter()
            .any(|job| job.item_ref == "FG-NOROUTE" && job.reason == "no_routing"),
        "isolated: a job with no routing is reported, never given silent zero minutes",
    )?;
    check(
        schedule.scheduled() + schedule.unscheduled.len() == snapshot.jobs.len(),
        "isolated: every job is placed or reported",
    )?;
    let mut short = snapshot.clone();
    short.horizon_days = 1;
    let short_schedule = sequence(&short);
    check(
        short_schedule
            .unscheduled
            .iter()
            .any(|job| job.item_ref == BIG && job.reason == "capacity"),
        "isolated: a one-day horizon reports the overflow instead of dropping it",
    )?;

    // One order's operations stay in order: op 10 cannot fit day one, so op 20
    // must not run on day one either.
    let chain_machines = BTreeMap::from([
        (
            "MC-A".to_owned(),
            Machine {
                id: 2,
                machine_ref: "MC-A".to_owned(),
                work_centre_ref: "WC-A".to_owned(),
                minutes_per_day: decimal("100"),
                calendar: BTreeMap::from([(date(DAY_TWO), decimal("200"))]),
            },
        ),
        (
            "MC-B".to_owned(),
            Machine {
                id: 3,
                machine_ref: "MC-B".to_owned(),
                work_centre_ref: "WC-B".to_owned(),
                minutes_per_day: decimal("300"),
                calendar: BTreeMap::new(),
            },
        ),
    ]);
    let chain_job = |operation: i32, machine: &str, work_centre: &str, minutes: &str| Job {
        planned_order_id: 9,
        operation_number: operation,
        order_number: "P9".to_owned(),
        item_ref: "FG-CHAIN".to_owned(),
        machine_ref: machine.to_owned(),
        work_centre_ref: work_centre.to_owned(),
        minutes: decimal(minutes),
        need_date: date(AS_OF),
        attributes: Attributes::new(),
        reason: "",
    };
    let chain_snapshot = Snapshot {
        as_of: date(AS_OF),
        horizon_days: 2,
        machines: chain_machines,
        jobs: vec![
            chain_job(10, "MC-A", "WC-A", "120"),
            chain_job(20, "MC-B", "WC-B", "50"),
        ],
        reserved: Vec::<Reservation>::new(),
        changeovers: Changeovers::new(),
    };
    let chain = sequence(&chain_snapshot);
    let day_of = |operation: i32| {
        chain
            .days
            .iter()
            .flat_map(|day| day.placements.iter())
            .find(|placement| placement.operation_number == operation)
            .map(|placement| placement.day)
    };
    check(
        day_of(10) == Some(date(DAY_TWO)),
        "isolated: operation 10 overflows to the second day",
    )?;
    check(
        day_of(20).is_some_and(|day| Some(day) >= day_of(10)),
        "isolated: operation 20 is never placed before operation 10",
    )?;
    check(
        day_of(20) != Some(date(AS_OF)),
        "isolated: operation 20 is not run on the first day while operation 10 waits",
    )?;

    let mut pinned = chain_snapshot.clone();
    let mut firm = Reservation {
        planned_order_id: 9,
        operation_number: 20,
        machine_ref: "MC-B".into(),
        ..Reservation::default()
    };
    firm.day = date(DAY_TWO);
    pinned.reserved.push(firm);
    let across = sequence(&pinned);
    check(
        across.scheduled() == 2 && across.placements().all(|p| p.day == date(DAY_TWO)),
        "isolated: operation 10 can use another machine on the day of firmed operation 20",
    )?;
    pinned.reserved[0].machine_ref = "MC-A".into();
    pinned.jobs[1] = chain_job(20, "MC-A", "WC-A", "50");
    let together = sequence(&pinned);
    check(
        together
            .placements()
            .map(|p| (p.operation_number, p.position, p.reserved))
            .eq([(10, 1, false), (20, 2, true)])
            && !together.days[0].over_capacity,
        "isolated: the predecessor comes before the firm on a shared machine",
    )?;
    pinned.horizon_days = 3;
    let calendar = &mut pinned
        .machines
        .get_mut("MC-A")
        .ok_or(Error::Invalid)?
        .calendar;
    calendar.insert(date(DAY_TWO), decimal("100"));
    calendar.insert(
        bilibi_planning_sequencing::add_days(date(DAY_TWO), 1),
        decimal("200"),
    );
    let too_late = sequence(&pinned);
    check(
        too_late
            .unscheduled
            .iter()
            .any(|job| job.operation_number == 10 && job.reason == "precedence"),
        "isolated: a predecessor cannot run after the firm day",
    )?;

    // Two machines cover one work centre: both are used, neither is over.
    let shared_machines = BTreeMap::from([
        (
            "MC-01".to_owned(),
            Machine {
                id: 4,
                machine_ref: "MC-01".to_owned(),
                work_centre_ref: COAT.to_owned(),
                minutes_per_day: decimal("100"),
                calendar: BTreeMap::new(),
            },
        ),
        (
            "MC-02".to_owned(),
            Machine {
                id: 5,
                machine_ref: "MC-02".to_owned(),
                work_centre_ref: COAT.to_owned(),
                minutes_per_day: decimal("100"),
                calendar: BTreeMap::new(),
            },
        ),
    ]);
    let shared_snapshot = Snapshot {
        as_of: date(AS_OF),
        horizon_days: 2,
        machines: shared_machines,
        jobs: (1..=3)
            .map(|index| Job {
                planned_order_id: index,
                operation_number: 1,
                order_number: format!("P{index}"),
                item_ref: "FG-SHARED".to_owned(),
                machine_ref: String::new(),
                work_centre_ref: COAT.to_owned(),
                minutes: decimal("60"),
                need_date: date(AS_OF),
                attributes: Attributes::new(),
                reason: "",
            })
            .collect(),
        reserved: Vec::<Reservation>::new(),
        changeovers: Changeovers::new(),
    };
    let shared = sequence(&shared_snapshot);
    let mut per_machine: BTreeMap<String, usize> = BTreeMap::new();
    for placement in shared.placements() {
        *per_machine
            .entry(placement.machine_ref.clone())
            .or_default() += 1;
    }
    check(
        per_machine.get("MC-01").copied().unwrap_or(0) > 0
            && per_machine.get("MC-02").copied().unwrap_or(0) > 0,
        "isolated: two machines covering one work centre both receive work",
    )?;
    check(
        shared
            .days
            .iter()
            .all(|day| day.over_capacity || day.minutes + day.changeover_minutes <= day.capacity),
        "isolated: sharing a work centre never exceeds a machine's capacity",
    )?;
    Ok(())
}
