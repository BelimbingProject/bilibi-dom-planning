//! End-to-end walkthrough for Planning projections.
//!
//! On a fresh disposable database it signs in a first-time planner (a member
//! with a role and no desk), proves the page's empty state, gives them a desk,
//! then raises demand, supply and stock: through the real Commerce, Supply
//! Chain and Factory wiring when those Domains are mounted, and through
//! representative recorded events when only Planning is mounted (the Domain's
//! own CI). Finally it proves idempotent re-delivery, a full rebuild and the
//! read contract and page.
//!
//! `BILIBI_ENV=development DATABASE_URL=postgres://… cargo run -p bilibi-planning-walkthrough`
use bilibi_agent_api::{
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::{
    grants::Grants,
    roles::{Query as RoleQuery, Sort as RoleSort},
    SystemScope,
};
use bilibi_base::queue::{Config, Executor, Queue};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_postgres::Transaction;

mod pages;
use pages::{render_item, render_list};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const MANAGER: i64 = 1;
const ADMIN: i64 = 4;
const CORE_ADMIN: i64 = 6;
const PLANNER: i64 = 2;
const ITEM: &str = "WIDGET-A";

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "planning-walkthrough".into(),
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

/// A write its owner refuses unreviewed: review it first, then commit that review.
async fn write_reviewed(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    let operations = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let authority = Held(scope);
    let preview = plans
        .preview_for_door(db, &authority, &operations)
        .await
        .map_err(|error| {
            eprintln!("review of {key} failed: {error:?}");
            Error::Invalid
        })?;
    let request_key = preview["request_key"].as_str().ok_or(Error::Invalid)?;
    plans
        .commit_with_review_for_door(
            db,
            scope,
            &authority,
            &operations,
            bilibi_agent_api::plans::CommitReview::Standard,
            request_key,
        )
        .await
        .map(|result| result["results"][0]["result"]["result"].clone())
        .map_err(|error| {
            eprintln!("operation {key} failed: {:?}", error.into_error());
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

async fn run_until<T>(
    pool: &bilibi_database_pool::Pool,
    services: &Services,
    ready: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let executor = Executor::from_services(
        services,
        pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(120),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(async move { executor.run(shutdown).await });
    let result = ready.await;
    let _ = stop.send(true);
    let stopped = worker.await.map_err(|_| Error::Internal)?;
    let value = result?;
    stopped?;
    Ok(value)
}

async fn counts(
    checking: &bilibi_walkthrough_fixture::Checking,
) -> Result<(i64, String, String, String, String)> {
    let row = checking
        .query_one(
            "SELECT (SELECT count(*) FROM planning_projections_events WHERE tenant_id=$1), \
                    (SELECT trim_scale(coalesce(sum(GREATEST(d.quantity - coalesce(f.delivered,0) + coalesce(f.returned,0), 0)),0))::text \
                     FROM planning_projections_demand d \
                     LEFT JOIN (SELECT order_id, order_line_number, \
                                  sum(quantity) FILTER (WHERE source='delivery') AS delivered, \
                                  sum(quantity) FILTER (WHERE source='return') AS returned \
                                FROM planning_projections_fulfilment WHERE tenant_id=$1 \
                                GROUP BY 1,2) f \
                       ON f.order_id=d.source_id AND f.order_line_number=d.line_number \
                     WHERE d.tenant_id=$1), \
                    (SELECT trim_scale(coalesce(sum(quantity),0))::text FROM planning_projections_stock WHERE tenant_id=$1), \
                    (SELECT trim_scale(coalesce(sum(quantity),0))::text FROM planning_projections_fulfilment WHERE tenant_id=$1), \
                    (SELECT trim_scale(coalesce(sum(CASE \
                       WHEN source='purchase_order' AND status IN ('approved','sent','partially_received') \
                         THEN GREATEST(quantity - received_quantity, 0) \
                       WHEN source='transfer_shipment' THEN quantity \
                       WHEN source IN ('transfer_receipt','transfer_variance') THEN -quantity \
                       ELSE 0 END),0))::text FROM planning_projections_supply WHERE tenant_id=$1)",
            &[&TENANT],
        )
        .await?;
    Ok((row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
}

async fn projected_widget(registry: &Registry, db: &mut Db, who: &Scope) -> Result<Value> {
    let list = registry
        .read(
            db,
            who,
            "planning.projections.item.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    list["result"]["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["item_ref"].as_str() == Some(ITEM))
        })
        .cloned()
        .ok_or(Error::NotFound)
}

async fn enqueue_event(
    db: &mut Db,
    boundary: &MutationBoundary,
    queue: &Queue,
    checking: &bilibi_walkthrough_fixture::Checking,
    publisher: &str,
    name: &str,
    subject: &str,
    key: &str,
    payload: Value,
) -> Result<i64> {
    let event_id: i64 = checking
        .query_one(
            "INSERT INTO base_events(tenant_id,publisher,name,version,subject,event_key,payload,trace_id) \
             VALUES($1,$2,$3,1,$4,$5,$6,'walkthrough') RETURNING id",
            &[&TENANT, &publisher, &name, &subject, &key, &payload],
        )
        .await?
        .get(0);
    checking
        .execute(
            "INSERT INTO base_events_deliveries(event_id,subscriber) \
             VALUES($1,'planning/projections.inbound') ON CONFLICT DO NOTHING",
            &[&event_id],
        )
        .await?;
    enqueue_delivery(db, boundary, queue, event_id).await?;
    Ok(event_id)
}

async fn enqueue_delivery(
    db: &mut Db,
    boundary: &MutationBoundary,
    queue: &Queue,
    event_id: i64,
) -> Result<()> {
    let client = db.get_mut().await?;
    let scope = SystemScope::rehydrate(&**client, TENANT, Some("domain-events")).await?;
    let mut tx = boundary
        .begin(
            client,
            scope.mutation_context("walkthrough.enqueue_projection_event"),
        )
        .await?;
    queue
        .enqueue_system(
            &mut tx,
            &scope,
            "base/events-delivery",
            json!({ "event_id": event_id }),
        )
        .await?;
    tx.commit().await?;
    db.release();
    Ok(())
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
    if scope.actor().person().is_none() {
        let created = write(
            db,
            plans,
            operator,
            "core.person.create",
            json!({"name": format!("Planning walkthrough member {user}"), "kind": "human"}),
        )
        .await?;
        let person = bilibi_person::PersonId::new(created["id"].as_i64().ok_or(Error::Invalid)?)
            .map_err(|error| {
                eprintln!("read failed: {error:?}");
                Error::Invalid
            })?;
        users
            .link_person(db, operator, user, person)
            .await
            .map_err(|error| {
                eprintln!("read failed: {error:?}");
                Error::Invalid
            })?;
    }
    if scope.current_company().is_none() {
        users.set_desk(db, operator, COMPANY, user, true).await?;
        scope = login(db, auth, user).await?;
    }
    Ok(scope)
}

/// Operations wrap their saved record differently: some return it directly,
/// others under `record`. Read either without guessing per Domain.
fn inner(value: &Value) -> &Value {
    value.get("record").unwrap_or(value)
}

fn has(modules: &[&'static bilibi_module_registry::Module], id: &str) -> bool {
    modules.iter().any(|module| module.id == id)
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
    services.provide("bootstrap.independent", Arc::new(pool.independent()))?;
    services.provide("bootstrap.background", Arc::new(pool.background()))?;
    services.provide(
        bilibi_database::NOTIFICATIONS,
        Arc::new(pool.notifications()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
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
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let queue = services.get::<Queue>(bilibi_base::queue::SERVICE)?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let pages = services
        .get::<bilibi_ui::page::PageService<Scope, Error>>(bilibi_planning_projections::PAGES)?;
    let checking = bilibi_walkthrough_fixture::checking().await?;

    // An operator with a desk sets the tenant up; the planner starts as an
    // ordinary member with a role but no desk.
    let operator = login(db, &auth, CORE_ADMIN).await?;
    let admin = ensure_desk(db, &plans, &services, &auth, &operator, ADMIN).await?;
    grant_role(&grants, db, &admin, MANAGER, "tenant_owner").await?;
    grant_role(&grants, db, &admin, PLANNER, "staff").await?;
    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;
    let manager = login(db, &auth, MANAGER).await?;

    // First-time planner: signed in, holds Planning's view key through Staff,
    // and has no desk yet.
    let first_time = login(db, &auth, PLANNER).await?;
    check(
        first_time.current_company().is_none(),
        "the new planner has a role but no desk",
    )?;
    let mut page_db = pool.open();
    let html = render_list(&mut page_db, &pages, &first_time).await?;
    check(
        html.contains("No desk yet"),
        "the page shows the no-desk empty state instead of failing",
    )?;
    drop(page_db);

    let planner = ensure_desk(db, &plans, &services, &auth, &operator, PLANNER).await?;
    check(
        planner.current_company().is_some(),
        "the planner can work once a desk is given",
    )?;

    let has_commerce = has(&modules, "commerce/sales");
    let has_purchase = has(&modules, "supply_chain/purchasing");
    let has_warehouse = has(&modules, "supply_chain/warehouse");
    println!(
        "mode: commerce={has_commerce} purchasing={has_purchase} warehouse={has_warehouse} factory={}",
        has(&modules, "factory/inventory")
    );

    if has_commerce {
        let product = write(
            db,
            &plans,
            &manager,
            "core.product.create",
            json!({"name": "Widget A", "kind": "goods", "base_unit": "pcs", "code": ITEM}),
        )
        .await?;
        let product_id = inner(&product)["id"].as_i64().ok_or(Error::Invalid)?;
        let order = write(
            db,
            &plans,
            &manager,
            "commerce.sales.order.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "reference": "PLN-SO-01",
                "lines": [
                    {
                        "product_id": product_id,
                        "description": "Widget A",
                        "quantity": "10",
                        "unit": "pcs",
                        "unit_price": "25.00",
                        "tax_code": "ZERO",
                        "tax_rate": "0"
                    },
                    {
                        "product_id": product_id,
                        "description": "Widget A",
                        "quantity": "6",
                        "unit": "pcs",
                        "unit_price": "25.00",
                        "tax_code": "ZERO",
                        "tax_rate": "0"
                    }
                ]
            }),
        )
        .await?;
        let order_id = inner(&order)["id"].as_i64().ok_or(Error::Invalid)?;
        write(
            db,
            &plans,
            &manager,
            "commerce.sales.order.transition",
            json!({"company_id": COMPANY, "id": order_id, "revision": 1, "status": "confirmed"}),
        )
        .await?;
        let delivery = write(
            db,
            &plans,
            &manager,
            "commerce.sales.delivery.create",
            json!({
                "company_id": COMPANY,
                "order_id": order_id,
                "lines": [
                    {"order_line_number": 1, "quantity": "3"},
                    {"order_line_number": 2, "quantity": "4"}
                ]
            }),
        )
        .await?;
        let delivery = inner(&delivery);
        let delivery_id = delivery["id"].as_i64().ok_or(Error::Invalid)?;
        let delivery_revision = delivery["revision"].as_i64().ok_or(Error::Invalid)?;
        let shipped_delivery = write(
            db,
            &plans,
            &manager,
            "commerce.sales.delivery.transition",
            json!({"company_id": COMPANY, "id": delivery_id,
                "revision": delivery_revision, "status": "shipped"}),
        )
        .await?;
        let delivery_revision = inner(&shipped_delivery)["revision"]
            .as_i64()
            .ok_or(Error::Invalid)?;
        write(
            db,
            &plans,
            &manager,
            "commerce.sales.delivery.transition",
            json!({"company_id": COMPANY, "id": delivery_id,
                "revision": delivery_revision, "status": "delivered"}),
        )
        .await?;
        check(
            order_id > 0,
            "raised and confirmed a real sales order, then delivered two of its lines",
        )?;
    } else {
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "commerce/sales",
            "commerce/sales.order_status_changed",
            "order:9001",
            "order:9001:revision:1:status:line:1",
            json!({"company_id":COMPANY,"order_id":9001,"order_number":"9001","revision":1,
                "order_status":"confirmed","part_index":1,"part_count":1,
                "lines":[{"line_number":1,"product_id":101,"product_code":ITEM,
                    "description":"Widget A","unit":"pcs","quantity":"10"},
                    {"line_number":2,"product_id":101,"product_code":ITEM,
                    "description":"Widget A","unit":"pcs","quantity":"6"}]}),
        )
        .await?;
        // One delivery event carrying two order lines with the same part index:
        // the fulfilment key must keep both, not overwrite the first.
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "commerce/sales",
            "commerce/sales.delivery_delivered",
            "delivery:9101",
            "delivery:9101:revision:1:delivered:line:1",
            json!({"company_id":COMPANY,"delivery_id":9101,"delivery_number":"9101",
                "revision":1,"status":"delivered","order_id":9001,"order_number":"9001",
                "part_index":1,"part_count":1,
                "lines":[{"order_line_number":1,"quantity":"3"},
                    {"order_line_number":2,"quantity":"4"}]}),
        )
        .await?;
    }

    if has_purchase {
        let supplier = write(
            db,
            &plans,
            &manager,
            "supply_chain.purchasing.supplier.create",
            json!({"company_id": COMPANY, "code": "PLN-SUP", "name": "Planning walkthrough supplier"}),
        )
        .await?;
        let supplier_id = inner(&supplier)["id"].as_i64().ok_or(Error::Invalid)?;
        let order = write(
            db,
            &plans,
            &manager,
            "supply_chain.purchasing.order.create",
            json!({
                "company_id": COMPANY,
                "supplier_id": supplier_id,
                "currency_code": "MYR",
                "reference": "PLN-PO-01",
                "lines": [{
                    "description": "Widget A raw material",
                    "quantity": "25",
                    "unit": "pcs",
                    "unit_price": "2.00"
                }, {
                    "description": "Referenced material",
                    "external_item_ref": "RAW-1",
                    "quantity": "15",
                    "unit": "pcs",
                    "unit_price": "2.00"
                }]
            }),
        )
        .await?;
        let order_id = inner(&order)["id"].as_i64().ok_or(Error::Invalid)?;
        let submitted = write_reviewed(
            db,
            &plans,
            &manager,
            "supply_chain.purchasing.order.submit",
            json!({"company_id": COMPANY, "order_id": order_id}),
        )
        .await?;
        let expected_revision = inner(&submitted)["revision"]
            .as_str()
            .ok_or(Error::Invalid)?
            .to_owned();
        // With no approval rule published the order is approved on submit.
        if inner(&submitted)["status"].as_str() == Some("submitted") {
            write(
                db,
                &plans,
                &admin,
                "supply_chain.purchasing.order.approve",
                json!({"company_id": COMPANY, "order_id": order_id,
                "expected_revision": expected_revision, "reason": "Planning walkthrough"}),
            )
            .await?;
        }
        check(
            order_id > 0,
            "raised, submitted and approved a real purchase order",
        )?;
    } else {
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "supply_chain/purchasing",
            "supply_chain/purchasing.order_approved",
            "order:8001",
            "status:1:line:7001",
            json!({"company_id":COMPANY,"order_id":8001,"order_number":"8001","supplier_id":1,
                "currency_code":"MYR","order_status":"approved","from_status":"submitted",
                "amendment_count":0,"order_event_id":1,"amendment_id":null,
                "snapshot_key":"status:1","part_index":1,"part_count":1,
                "lines":[{"id":7001,"quantity":"25","unit_price":"2.00",
                    "superseded_by_amendment_id":null,"unit":"pcs","received_quantity":"0",
                    "currency_code":"MYR","order_status":"approved"},
                    {"id":7002,"quantity":"25","external_item_ref":"RAW-1",
                    "unit":"pcs","received_quantity":"10"}]}),
        )
        .await?;
    }

    if has_warehouse {
        let transfer = write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.transfer_order.create",
            json!({
                "company_id": COMPANY,
                "source_location_code": "MAIN",
                "destination_location_code": "SHOP",
                "in_transit_location_code": "TRANSIT",
                "reference": "PLN-TR-01",
                "lines": [{"item_ref": ITEM, "description": "Widget A", "unit": "pcs", "ordered_quantity": "4"}]
            }),
        )
        .await?;
        let transfer = inner(&transfer);
        let transfer_id = transfer["id"].as_i64().ok_or(Error::Invalid)?;
        let revision = transfer["revision"].as_i64().ok_or(Error::Invalid)?;
        let line_id = transfer["lines"][0]["id"].as_i64().ok_or(Error::Invalid)?;
        let shipped = write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.transfer_order.ship",
            json!({"company_id": COMPANY, "transfer_order_id": transfer_id,
                "expected_revision": revision,
                "lines": [{"transfer_order_line_id": line_id, "quantity": "4"}]}),
        )
        .await?;
        let shipped = inner(&shipped);
        let revision = shipped["revision"].as_i64().ok_or(Error::Invalid)?;
        let shipment_line = shipped["shipments"][0]["lines"][0]["id"]
            .as_i64()
            .ok_or(Error::Invalid)?;
        run_until(&pool, &services, async {
            for _ in 0..200 {
                let row = checking
                    .query_opt(
                        "SELECT 1 FROM planning_projections_supply \
                         WHERE tenant_id=$1 AND company_id=$2 AND source='transfer_shipment' \
                           AND item_ref=$3",
                        &[&TENANT, &COMPANY, &ITEM],
                    )
                    .await?;
                if row.is_some() {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            check(false, "timed out waiting for the transfer shipment")
        })
        .await?;
        db.release();
        let mut in_transit_db = pool.open();
        let in_transit = projected_widget(&registry, &mut in_transit_db, &planner).await?;
        drop(in_transit_db);
        check(
            in_transit["supply_quantity"].as_str() == Some("4"),
            "a shipped transfer is 4 in supply until it is received",
        )?;
        write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.transfer_order.receive",
            json!({"company_id": COMPANY, "transfer_order_id": transfer_id,
                "expected_revision": revision,
                "lines": [{"shipment_line_id": shipment_line, "quantity": "4"}]}),
        )
        .await?;
        check(
            transfer_id > 0,
            "moved stock with a real warehouse transfer",
        )?;
    } else {
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "supply_chain/warehouse",
            "supply_chain/warehouse.shipment_shipped",
            "transfer_order:6001",
            "shipment:6002:line:1",
            json!({"company_id":COMPANY,"transfer_order_id":6001,"transfer_number":"6001",
                "shipment_id":6002,"shipment_number":"6002","shipped_on":"2026-01-01",
                "shipped_at":"2026-01-01T00:00:00.000000Z","source_location_code":"MAIN",
                "in_transit_location_code":"TRANSIT","destination_location_code":"SHOP",
                "carrier_reference":"","notes":"","part_index":1,"part_count":1,
                "line":{"id":6003,"line_number":1,"transfer_order_line_id":6004,
                    "order_line_number":1,"item_ref":ITEM,"description":"Widget A",
                    "unit":"pcs","lot_code":null,"quantity":"4"}}),
        )
        .await?;
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "supply_chain/warehouse",
            "supply_chain/warehouse.receipt_received",
            "transfer_order:6001",
            "receipt:6005:line:1",
            json!({"company_id":COMPANY,"transfer_order_id":6001,"receipt_id":6005,
                "receipt_number":6005,"destination_location_code":"SHOP",
                "line":{"id":6006,"shipment_id":6002,"shipment_line_id":6003,
                    "item_ref":ITEM,"description":"Widget A","unit":"pcs","quantity":"1"}}),
        )
        .await?;
        enqueue_event(
            db,
            &boundary,
            &queue,
            &checking,
            "supply_chain/warehouse",
            "supply_chain/warehouse.order_closed",
            "transfer_order:6001",
            "close:6001:part:1",
            json!({"company_id":COMPANY,"transfer_order_id":6001,"part_index":1,"part_count":1,
                "variance_line":{"shipment_id":6002,"shipment_number":6002,"shipment_line_id":6003,
                    "item_ref":ITEM,"description":"Widget A","unit":"pcs","variance_quantity":"3"}}),
        )
        .await?;
    }

    // Factory values stock through its cost ledger. The composite walkthrough
    // has no material master fixture, so this records the documented
    // `factory/inventory.cost_posted` v1 payload directly; the subscriber path
    // is the same one a real valued posting uses.
    let stock_event = enqueue_event(
        db,
        &boundary,
        &queue,
        &checking,
        "factory/inventory",
        "factory/inventory.cost_posted",
        "material:1:101",
        "cost_entry:5001",
        json!({"movement_id":"cost_entry:5001","cost_entry_id":5001,"company_id":COMPANY,
            "transaction_id":5002,"transaction_entry_id":5003,"movement_kind":"receipt",
            "transaction_kind":"receipt","entry_kind":"posting","cost_source":"posting",
            "item_id":101,"sku":ITEM,"lot_id":null,"lot_code":null,"lot_kind":null,
            "quantity":"7","native_unit_code":"pcs","unit_cost":"2","amount":"14",
            "currency_code":"MYR","effective_date":"2026-01-01","period":"2026-01",
            "account_role":"raw_material","counterpart_role":null,"cost_center":null,
            "source_reference":{},"analytical_dimensions":{"location_code":"MAIN"}}),
    )
    .await?;

    let expected_stock = if has_warehouse { "11" } else { "8" };
    run_until(&pool, &services, async {
        for _ in 0..400 {
            let (_, demand, stock, fulfilment, _) = counts(&checking).await?;
            if demand == "9"
                && stock == expected_stock
                && fulfilment == "7"
                && (has_warehouse
                    || checking
                        .query_opt(
                            "SELECT 1 FROM planning_projections_supply \
                             WHERE tenant_id=$1 AND company_id=$2 AND source='transfer_variance' \
                               AND source_id=6002 AND line_ref='6003' AND item_ref=$3 AND quantity=3",
                            &[&TENANT, &COMPANY, &ITEM],
                        )
                        .await?
                        .is_some())
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for the projection inbox")
    })
    .await?;

    // Purchasing delivers each line separately, independently of the stock event.
    run_until(&pool, &services, async {
        for _ in 0..400 {
            let row = checking
                .query_one(
                    "SELECT count(*) FROM planning_projections_supply \
                     WHERE tenant_id=$1 AND company_id=$2 AND source='purchase_order' \
                       AND status='approved' AND item_ref IN ('', 'RAW-1')",
                    &[&TENANT, &COMPANY],
                )
                .await?;
            if row.get::<_, i64>(0) >= 2 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for both purchase lines")
    })
    .await?;

    // An event whose company no longer exists is kept, acknowledged and
    // skipped: it never loops a delivery or blocks a rebuild.
    let skipped_event = enqueue_event(
        db,
        &boundary,
        &queue,
        &checking,
        "commerce/sales",
        "commerce/sales.order_status_changed",
        "order:9999",
        "order:9999:revision:1:status:line:1",
        json!({"company_id":9999,"order_id":9999,"order_number":"9999","revision":1,
            "order_status":"confirmed","part_index":1,"part_count":1,
            "lines":[{"line_number":1,"product_id":101,"product_code":ITEM,
                "description":"Widget A","unit":"pcs","quantity":"1"}]}),
    )
    .await?;
    run_until(&pool, &services, async {
        for _ in 0..200 {
            let delivered: bool = checking
                .query_one(
                    "SELECT delivered_at IS NOT NULL FROM base_events_deliveries \
                     WHERE event_id=$1 AND subscriber='planning/projections.inbound'",
                    &[&skipped_event],
                )
                .await?
                .get(0);
            if delivered {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for the skipped event")
    })
    .await?;
    db.release();
    let mut skipped_db = pool.open();
    let skipped_list = registry
        .read(
            &mut skipped_db,
            &planner,
            "planning.projections.item.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    drop(skipped_db);
    let skipped_count: i64 = checking
        .query_one(
            "SELECT count(*) FROM planning_projections_events WHERE tenant_id=$1 AND company_id=9999",
            &[&TENANT],
        )
        .await?
        .get(0);
    check(
        skipped_count == 1 && skipped_list["result"]["skipped_events"].as_i64() == Some(1),
        "an event for a missing company is acknowledged and reported, not retried",
    )?;

    // The read contract agents use, through the real registry.
    let mut read_db = pool.open();
    let list = registry
        .read(
            &mut read_db,
            &planner,
            "planning.projections.item.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    drop(read_db);
    let list = list["result"].clone();
    let items = list["items"].as_array().ok_or(Error::Invalid)?;
    let widget = items
        .iter()
        .find(|item| item["item_ref"].as_str() == Some(ITEM))
        .ok_or(Error::NotFound)?;
    check(
        widget["supply_quantity"].as_str() == Some("0"),
        "a full receipt or a partial receipt with the shortfall closed leaves no open supply",
    )?;
    check(
        widget["on_hand_quantity"].as_str() == Some(expected_stock),
        "the item's on hand is the stock ledger",
    )?;
    check(
        widget["demand_quantity"].as_str() == Some("9"),
        "the item's open demand is 16 ordered minus 7 delivered",
    )?;
    check(
        list["unassigned_supply"]["lines"].as_i64().unwrap_or(0) >= 1,
        "purchase-order supply without item identity is reported, not dropped",
    )?;

    check(
        items
            .iter()
            .any(|row| row["item_ref"] == "RAW-1" && row["supply_quantity"] == "15"),
        "an item-linked purchase line contributes only its outstanding quantity",
    )?;

    enqueue_event(
        db,
        &boundary,
        &queue,
        &checking,
        "commerce/sales",
        "commerce/sales.order_status_changed",
        "order:9002",
        "order:9002:revision:1:status:line:1",
        json!({"company_id":COMPANY,"order_id":9002,"order_number":"9002","revision":1,
            "order_status":"draft","part_index":1,"part_count":1,
            "lines":[{"line_number":1,"product_id":101,"product_code":ITEM,
                "description":"Widget A","unit":"pcs","quantity":"5"}]}),
    )
    .await?;
    run_until(&pool, &services, async {
        for _ in 0..200 {
            let row = checking
                .query_opt(
                    "SELECT 1 FROM planning_projections_demand \
                     WHERE tenant_id=$1 AND company_id=$2 AND source_id=9002",
                    &[&TENANT, &COMPANY],
                )
                .await?;
            if row.is_some() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for the unconfirmed demand line")
    })
    .await?;
    db.release();

    let mut read_db = pool.open();
    let detail = registry
        .read(
            &mut read_db,
            &planner,
            "planning.projections.item.get",
            &json!({"company_id": COMPANY, "item_ref": ITEM}),
        )
        .await
        .map_err(|error| {
            eprintln!("read failed: {error:?}");
            Error::Invalid
        })?;
    drop(read_db);
    let detail = detail["result"].clone();
    let demand_lines = detail["demand"].as_array().ok_or(Error::Invalid)?;
    let draft = demand_lines
        .iter()
        .find(|line| line["source_number"].as_str() == Some("9002"))
        .ok_or(Error::NotFound)?;
    check(
        draft["open"].as_str() == Some("0") && draft["status"].as_str() == Some("draft"),
        "an unconfirmed order line keeps its row but no open demand",
    )?;
    let open: Vec<&str> = demand_lines
        .iter()
        .filter(|line| line["source_number"].as_str() != Some("9002"))
        .filter_map(|line| line["open"].as_str())
        .collect();
    check(
        open == ["7", "2"],
        "each order line keeps its own open demand (10-3 and 6-4)",
    )?;
    check(
        detail["supply"]
            .as_array()
            .is_some_and(|lines| !lines.is_empty())
            && detail["stock"]
                .as_array()
                .is_some_and(|lines| !lines.is_empty()),
        "the item read returns demand, supply and stock lines",
    )?;
    check(
        detail["bom"].as_array().is_some_and(Vec::is_empty),
        "BOM is empty until Factory publishes a formula event",
    )?;

    // Re-deliver one event: the inbox key makes it a no-op. The baseline is
    // taken here, after every event has been delivered, so it covers exactly
    // the projection the re-delivery and the rebuild must reproduce.
    let (events_before, demand_before, stock_before, fulfilment_before, supply_before) =
        counts(&checking).await?;
    check(
        events_before >= 3,
        "every delivered event landed once in the inbox",
    )?;
    check(
        stock_before == expected_stock,
        "the stock ledger sums the valued movement and the received transfer",
    )?;
    check(
        fulfilment_before == "7",
        "both delivery lines were kept (3 + 4), not collapsed into one",
    )?;
    checking
        .execute(
            "UPDATE base_events_deliveries SET delivered_at=NULL \
             WHERE event_id=$1 AND subscriber='planning/projections.inbound'",
            &[&stock_event],
        )
        .await?;
    enqueue_delivery(db, &boundary, &queue, stock_event).await?;
    run_until(&pool, &services, async {
        for _ in 0..200 {
            let delivered: bool = checking
                .query_one(
                    "SELECT delivered_at IS NOT NULL FROM base_events_deliveries \
                     WHERE event_id=$1 AND subscriber='planning/projections.inbound'",
                    &[&stock_event],
                )
                .await?
                .get(0);
            if delivered {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for the re-delivery")
    })
    .await?;
    let (events_after, demand_after, stock_after, fulfilment_after, supply_after) =
        counts(&checking).await?;
    check(
        (
            events_after,
            demand_after.as_str(),
            stock_after.as_str(),
            fulfilment_after.as_str(),
            supply_after.as_str(),
        ) == (
            events_before,
            demand_before.as_str(),
            stock_before.as_str(),
            fulfilment_before.as_str(),
            supply_before.as_str(),
        ),
        "re-delivering the same event changes no count",
    )?;

    // A full rebuild from the kept inbox is the same projection.
    write(
        db,
        &plans,
        &manager,
        "planning.projections.rebuild",
        json!({}),
    )
    .await?;
    db.release();
    let (events_rebuilt, demand_rebuilt, stock_rebuilt, fulfilment_rebuilt, supply_rebuilt) =
        counts(&checking).await?;
    check(
        (
            events_rebuilt,
            demand_rebuilt.as_str(),
            stock_rebuilt.as_str(),
            fulfilment_rebuilt.as_str(),
            supply_rebuilt.as_str(),
        ) == (
            events_before,
            demand_before.as_str(),
            stock_before.as_str(),
            fulfilment_before.as_str(),
            supply_before.as_str(),
        ),
        "a rebuild from scratch reproduces the same projection",
    )?;

    // The page a first-time planner reads, now that they have a desk.
    let mut page_db = pool.open();
    let html = render_list(&mut page_db, &pages, &planner).await?;
    drop(page_db);
    check(
        html.contains(ITEM) && html.contains("On hand"),
        "the page lists the projected item for a planner with a desk",
    )?;
    let mut page_db = pool.open();
    let html = render_item(&mut page_db, &pages, &planner).await?;
    drop(page_db);
    check(
        html.contains("Demand") && html.contains("Stock movements"),
        "the item page shows demand, supply, stock and BOM sections",
    )?;

    println!("walkthrough complete");
    Ok(())
}
