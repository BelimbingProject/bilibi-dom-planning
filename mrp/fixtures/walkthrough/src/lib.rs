//! End-to-end walkthrough for Planning MRP.
//!
//! It proves the same 3-level BOM explosion twice:
//!
//! - **composed**: the whole Planning Domain (projections and MRP) mounted in
//!   the Platform. It signs in a first-time planner, gives them a desk, sets
//!   item policies and projection inputs, runs MRP through the real agent
//!   contract, reads the recorded run back, firms and cancels planned orders,
//!   and renders the pages.
//! - **isolated**: the pure engine over a hand-built snapshot, with the same
//!   BOM, lead times, lot sizes and existing supply, checking the same numbers
//!   without a database.
//!
//! `BILIBI_ENV=development DATABASE_URL=postgres://… cargo run -p bilibi-planning-mrp-walkthrough`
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
use bilibi_planning_mrp::{explode, BomLine, ItemQuantity, OrderSource, Policy, Snapshot};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, str::FromStr};
use tokio_postgres::Transaction;

mod pages;
use pages::{render_run, render_runs};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const MANAGER: i64 = 1;
const ADMIN: i64 = 4;
const CORE_ADMIN: i64 = 6;
const PLANNER: i64 = 2;
const AS_OF: &str = "2026-11-06";
const HORIZON: i64 = 30;
const FG: &str = "FG-A";
const SUB: &str = "SA-B";
const RAW: &str = "RM-C";
const RAW_2: &str = "RM-D";
const NO_BOM: &str = "FG-NOBOM";

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "planning-mrp-walkthrough".into(),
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
            json!({"name": format!("MRP walkthrough member {user}"), "kind": "human"}),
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

/// Arranges one projection input row. The projections walkthrough owns the
/// event path that fills these tables; this walkthrough starts after it, with
/// items, demand, supply, stock and BOM already projected, and Factory's
/// formula event does not exist yet, so the BOM rows stand in for it.
async fn arrange(checking: &bilibi_walkthrough_fixture::Checking) -> Result<()> {
    for (source_id, line, item, quantity) in [
        (9001i64, 1i32, FG, "10"),
        (9002, 1, SUB, "2"),
        (9003, 1, NO_BOM, "1"),
    ] {
        checking
            .execute(
                "INSERT INTO planning_projections_demand \
                 (tenant_id,company_id,source,source_id,source_number,line_number,item_ref,item_id, \
                  description,unit,quantity,status,revision,event_id,occurred_at,updated_at) \
                 VALUES($1,$2,'sales_order',$3,$4,$5,$6,101,'Fixture item','pcs',$7::text::numeric, \
                        'confirmed',1,1,now(),now())",
                &[&TENANT, &COMPANY, &source_id, &source_id.to_string(), &line, &item, &quantity],
            )
            .await?;
    }
    for (source, source_id, item, quantity, received, status) in [
        ("purchase_order", 8001i64, FG, "3", "0", "approved"),
        ("transfer_shipment", 6001, SUB, "2", "0", "shipped"),
        // This closed shipment must not offset the demand for SA-B.
        ("transfer_shipment", 6002, SUB, "4", "0", "in_transit"),
        ("transfer_receipt", 6003, SUB, "1", "0", "received"),
        ("transfer_variance", 6002, SUB, "3", "0", "closed"),
        ("purchase_order", 8002, RAW, "2", "0", "approved"),
    ] {
        checking
            .execute(
                "INSERT INTO planning_projections_supply \
                 (tenant_id,company_id,source,source_id,source_number,line_ref,item_ref,description, \
                  unit,quantity,received_quantity,status,revision,event_id,occurred_at,updated_at) \
                 VALUES($1,$2,$3,$4,$5,'1',$6,'Fixture item','pcs',$7::text::numeric,$8::text::numeric,$9,1,1,now(),now())",
                &[&TENANT, &COMPANY, &source, &source_id, &source_id.to_string(), &item, &quantity, &received, &status],
            )
            .await?;
    }
    for (index, item, quantity) in [(1i64, FG, "2"), (2, SUB, "4"), (3, RAW, "1")] {
        checking
            .execute(
                "INSERT INTO planning_projections_stock \
                 (tenant_id,company_id,movement_ref,source,item_ref,item_id,location_code, \
                  movement_kind,quantity,unit,event_id,occurred_at) \
                 VALUES($1,$2,$3,'factory_inventory',$4,101,'MAIN','receipt',$5::text::numeric,'pcs',1,now())",
                &[&TENANT, &COMPANY, &format!("movement:{index}"), &item, &quantity],
            )
            .await?;
    }
    for (parent, component, line, quantity) in [
        (FG, SUB, 1i32, "2"),
        (SUB, RAW, 1, "1"),
        (SUB, RAW_2, 2, "3"),
    ] {
        checking
            .execute(
                "INSERT INTO planning_projections_bom \
                 (tenant_id,company_id,parent_item_ref,component_item_ref,line_number,quantity, \
                  unit,revision,source,event_id,updated_at) \
                 VALUES($1,$2,$3,$4,$5,$6::text::numeric,'pcs',1,'factory_formula',1,now())",
                &[&TENANT, &COMPANY, &parent, &component, &line, &quantity],
            )
            .await?;
    }
    Ok(())
}

async fn set_policies(db: &mut Db, plans: &Plans, planner: &Scope) -> Result<()> {
    for (item, source, lead, lot, minimum) in [
        (FG, "make", 3i64, "5", "0"),
        (SUB, "make", 2, "4", "0"),
        (RAW, "buy", 1, "0", "10"),
        (RAW_2, "buy", 0, "0", "0"),
        (NO_BOM, "make", 0, "0", "0"),
    ] {
        write(
            db,
            plans,
            planner,
            "planning.mrp.policy.set",
            json!({"company_id": COMPANY, "item_ref": item, "source": source,
                "lead_time_days": lead, "lot_size": lot, "minimum_order_quantity": minimum,
                "safety_stock": "0"}),
        )
        .await?;
    }
    Ok(())
}

fn line<'a>(lines: &'a [Value], item: &str) -> &'a Value {
    lines
        .iter()
        .find(|line| line["item_ref"].as_str() == Some(item))
        .expect("planned line")
}

fn order<'a>(orders: &'a [Value], item: &str) -> &'a Value {
    orders
        .iter()
        .find(|order| order["item_ref"].as_str() == Some(item))
        .expect("planned order")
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
    let mrp_pages =
        services.get::<bilibi_ui::page::PageService<Scope, Error>>(bilibi_planning_mrp::PAGES)?;
    let checking = bilibi_walkthrough_fixture::checking().await?;

    let operator = login(db, &auth, CORE_ADMIN).await?;
    let admin = ensure_desk(db, &plans, &services, &auth, &operator, ADMIN).await?;
    grant_role(&grants, db, &admin, MANAGER, "tenant_owner").await?;
    grant_role(&grants, db, &admin, PLANNER, "staff").await?;
    let planner = ensure_desk(db, &plans, &services, &auth, &operator, PLANNER).await?;

    println!("mode: composed");
    arrange(&checking).await?;
    set_policies(db, &plans, &planner).await?;
    let run = write(
        db,
        &plans,
        &planner,
        "planning.mrp.run.create",
        json!({"company_id": COMPANY, "as_of": AS_OF, "horizon_days": HORIZON,
            "item_filter": "", "default_lead_time_days": 0, "default_lot_size": "0",
            "default_minimum_order_quantity": "0", "default_safety_stock": "0"}),
    )
    .await?;
    let run_id = run["run_id"].as_i64().ok_or(Error::Invalid)?;
    let detail = registry
        .read(
            db,
            &planner,
            "planning.mrp.run.get",
            &json!({"company_id": COMPANY, "run_id": run_id}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?["result"]
        .clone();
    let lines = detail["lines"].as_array().ok_or(Error::Invalid)?;
    let orders = detail["orders"].as_array().ok_or(Error::Invalid)?;
    check(
        orders.len() == 5,
        "the run planned one order for each item that needed one",
    )?;
    check(
        line(lines, FG)["planned"].as_str() == Some("5"),
        "FG-A: 10 demanded, 2 on hand and 3 in supply net to 5, rounded up to its lot of 5",
    )?;
    check(
        line(lines, FG)["start_date"].as_str() == Some("2026-12-03"),
        "FG-A starts 3 lead-time days before the horizon end",
    )?;
    check(
        line(lines, SUB)["supply"].as_str() == Some("2")
            && line(lines, SUB)["planned"].as_str() == Some("8"),
        "SA-B: 5 FG-A batches need 10, plus 2 independent, net of 4 on hand and 2 in supply, rounded up to its lot of 4",
    )?;
    check(
        line(lines, SUB)["start_date"].as_str() == Some("2026-12-01"),
        "SA-B starts 2 days before FG-A's start: the second BOM level is offset, not flat",
    )?;
    check(
        line(lines, RAW)["planned"].as_str() == Some("10"),
        "RM-C: 8 needed, net of 1 on hand and 2 in supply, is pulled up to its minimum of 10",
    )?;
    check(
        line(lines, RAW)["start_date"].as_str() == Some("2026-11-30"),
        "RM-C starts 1 day before SA-B's start: the third BOM level carries its own lead time",
    )?;
    check(
        line(lines, RAW_2)["planned"].as_str() == Some("24"),
        "RM-D: 8 batches times 3 per batch is 24, with no lot size to round",
    )?;
    let no_bom: Vec<&Value> = detail["messages"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .filter(|message| message["kind"].as_str() == Some("no_bom"))
        .collect();
    check(
        no_bom.len() == 1 && no_bom[0]["item_ref"].as_str() == Some(NO_BOM),
        "a make item with no projected BOM is reported, not exploded as a silent zero",
    )?;

    let fg_order = order(orders, FG);
    let fg_id = fg_order["id"].as_i64().ok_or(Error::Invalid)?;
    let fg_version = fg_order["version"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &planner,
        "planning.mrp.planned_order.firm",
        json!({"company_id": COMPANY, "order_id": fg_id, "version": fg_version}),
    )
    .await?;
    let firmed = registry
        .read(
            db,
            &planner,
            "planning.mrp.run.get",
            &json!({"company_id": COMPANY, "run_id": run_id}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    let firmed_order = order(
        firmed["result"]["orders"]
            .as_array()
            .ok_or(Error::Invalid)?,
        FG,
    );
    check(
        firmed_order["status"].as_str() == Some("firmed")
            && firmed_order["firmed_via"].as_str() == Some("event"),
        "with no owning Domain mounted, firming records Planning's event",
    )?;
    let events: i64 = checking
        .query_one(
            "SELECT count(*) FROM base_events \
             WHERE tenant_id=$1 AND name='planning/mrp.planned_order_firmed'",
            &[&TENANT],
        )
        .await?
        .get(0);
    check(
        events == 1,
        "the firming event is in the same transaction as the order update",
    )?;
    let again = write(
        db,
        &plans,
        &planner,
        "planning.mrp.planned_order.firm",
        json!({"company_id": COMPANY, "order_id": fg_id, "version": fg_version}),
    )
    .await;
    check(
        again.is_err(),
        "a stale version cannot firm the same order twice",
    )?;

    let raw_order = order(orders, RAW);
    write(
        db,
        &plans,
        &planner,
        "planning.mrp.planned_order.cancel",
        json!({"company_id": COMPANY, "order_id": raw_order["id"],
            "version": raw_order["version"]}),
    )
    .await?;
    let cancelled = registry
        .read(
            db,
            &planner,
            "planning.mrp.run.get",
            &json!({"company_id": COMPANY, "run_id": run_id}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    check(
        order(
            cancelled["result"]["orders"]
                .as_array()
                .ok_or(Error::Invalid)?,
            RAW,
        )["status"]
            .as_str()
            == Some("cancelled"),
        "a planned order can be cancelled before anything is created",
    )?;

    let cross_company = write(
        db,
        &plans,
        &planner,
        "planning.mrp.run.create",
        json!({"company_id": 9999, "as_of": AS_OF, "horizon_days": HORIZON}),
    )
    .await;
    check(
        cross_company.is_err(),
        "a run for a company the planner cannot work in is refused",
    )?;

    // The pages, rendered exactly as the web host calls them. The fixture's
    // own unit lets its connection go first: one unit of work at a time.
    db.release();
    let mut page_db = pool.open();
    let runs_html = render_runs(&mut page_db, &mrp_pages, &planner).await?;
    drop(page_db);
    check(
        runs_html.contains(&format!("Run {}", run["run_number"].as_str().unwrap_or("")))
            || runs_html.contains("MRP-"),
        "the runs page lists the recorded run",
    )?;
    let mut page_db = pool.open();
    let run_html = render_run(&mut page_db, &mrp_pages, &planner, run_id).await?;
    drop(page_db);
    check(
        run_html.contains("Planned orders")
            && run_html.contains(&fg_order["order_number"].as_str().unwrap_or("").to_owned())
            && run_html.contains("Firm this order"),
        "the run page shows the planned orders with their firm action",
    )?;

    // The engine alone, on the same facts without a database.
    println!("mode: isolated");
    let mut policies = BTreeMap::new();
    let policy = |source, lead, lot: &str, minimum: &str| Policy {
        source,
        lead_time_days: lead,
        lot_size: decimal(lot),
        minimum_order_quantity: decimal(minimum),
        safety_stock: Decimal::ZERO,
        from_company_id: None,
    };
    policies.insert(FG.to_owned(), policy(OrderSource::Make, 3, "5", "0"));
    policies.insert(SUB.to_owned(), policy(OrderSource::Make, 2, "4", "0"));
    policies.insert(RAW.to_owned(), policy(OrderSource::Buy, 1, "0", "10"));
    policies.insert(RAW_2.to_owned(), policy(OrderSource::Buy, 0, "0", "0"));
    policies.insert(NO_BOM.to_owned(), policy(OrderSource::Make, 0, "0", "0"));
    let snapshot = Snapshot {
        as_of: date(AS_OF),
        horizon_days: HORIZON as i32,
        item_filter: String::new(),
        demand: vec![
            ItemQuantity {
                item_ref: FG.into(),
                quantity: decimal("10"),
            },
            ItemQuantity {
                item_ref: SUB.into(),
                quantity: decimal("2"),
            },
            ItemQuantity {
                item_ref: NO_BOM.into(),
                quantity: decimal("1"),
            },
        ],
        supply: vec![
            ItemQuantity {
                item_ref: FG.into(),
                quantity: decimal("3"),
            },
            ItemQuantity {
                item_ref: SUB.into(),
                quantity: decimal("2"),
            },
            ItemQuantity {
                item_ref: RAW.into(),
                quantity: decimal("2"),
            },
        ],
        stock: vec![
            ItemQuantity {
                item_ref: FG.into(),
                quantity: decimal("2"),
            },
            ItemQuantity {
                item_ref: SUB.into(),
                quantity: decimal("4"),
            },
            ItemQuantity {
                item_ref: RAW.into(),
                quantity: decimal("1"),
            },
        ],
        bom: vec![
            BomLine {
                parent_item_ref: FG.into(),
                component_item_ref: SUB.into(),
                quantity: decimal("2"),
            },
            BomLine {
                parent_item_ref: SUB.into(),
                component_item_ref: RAW.into(),
                quantity: decimal("1"),
            },
            BomLine {
                parent_item_ref: SUB.into(),
                component_item_ref: RAW_2.into(),
                quantity: decimal("3"),
            },
        ],
        policies,
        defaults: Policy::default(),
    };
    let plan = explode(&snapshot);
    let planned = |item: &str| {
        plan.lines
            .iter()
            .find(|line| line.item_ref == item)
            .and_then(|line| line.order.as_ref())
            .map(|order| order.quantity)
    };
    check(planned(FG) == Some(decimal("5")), "isolated: FG-A plans 5")?;
    check(planned(SUB) == Some(decimal("8")), "isolated: SA-B plans 8")?;
    check(
        planned(RAW) == Some(decimal("10")),
        "isolated: RM-C plans 10",
    )?;
    check(
        planned(RAW_2) == Some(decimal("24")),
        "isolated: RM-D plans 24",
    )?;
    check(
        plan.messages.iter().any(|message| message.kind == "no_bom"),
        "isolated: the no-BOM message comes from the engine itself",
    )?;
    check(
        plan.lines.iter().map(|line| line.level).max() == Some(2),
        "isolated: the explosion reached the third BOM level",
    )?;

    let component = |item: &str, quantity| BomLine {
        parent_item_ref: FG.into(),
        component_item_ref: item.into(),
        quantity,
    };
    for (gross, expected) in [
        ("2.000001", "1.000001"),
        ("0.000001", "0.000001"),
        ("0.000002", "0.000001"),
    ] {
        let result = explode(&Snapshot {
            demand: vec![ItemQuantity {
                item_ref: FG.into(),
                quantity: decimal(gross),
            }],
            bom: vec![component(SUB, decimal("0.5"))],
            ..Snapshot::default()
        });
        check(
            result
                .lines
                .iter()
                .any(|line| line.item_ref == SUB && line.planned == decimal(expected)),
            "isolated: lot for lot rounds the component like the stored net",
        )?;
    }
    let quantity = decimal("9000000000000000");
    let result = explode(&Snapshot {
        demand: vec![ItemQuantity {
            item_ref: FG.into(),
            quantity,
        }],
        bom: vec![
            component(RAW, decimal("9000000000000")),
            component(SUB, Decimal::ONE),
        ],
        ..Snapshot::default()
    });
    check(
        result
            .messages
            .iter()
            .any(|m| m.item_ref == RAW && m.kind == "quantity_precision")
            && result
                .lines
                .iter()
                .any(|line| line.item_ref == SUB && line.planned == quantity),
        "isolated: overflow names the missing component and keeps its sibling",
    )?;

    println!("walkthrough complete");
    Ok(())
}
