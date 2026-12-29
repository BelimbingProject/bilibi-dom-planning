//! Planning projections' registry contributions: the module descriptor with
//! its migration and services, the capability vocabulary, the two read-only
//! page routes and their menu entries, and the event subscriber.
use crate::{events::ProjectionSubscriber, web::Pages, Projections, MODULE, PAGES, SERVICE};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_events::{On, Subscriber, SUBSCRIBERS};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{Access, CompanyScope, Method, Route, ROUTES},
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;

pub const VIEW: &str = "planning.projections.view";
pub const REBUILD: &str = "planning.projections.rebuild";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Module {
        id: MODULE,
        layer: Layer::Domains,
        dependencies: &[
            "base/agent_api", "base/authz", "base/database", "base/events",
            "base/menu", "base/module_registry", "base/tenancy", "base/ui", "core/company",
        ],
        migrations: &[
            ("planning-projections-001-projections", include_str!("../migrations/001-projections.sql")),
        ],
        services: &[
            Service { id: SERVICE, factory: |_| Ok(Arc::new(Projections) as Arc<dyn std::any::Any + Send + Sync>) },
            Service { id: PAGES, factory: |_| Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(Pages))) as Arc<dyn std::any::Any + Send + Sync>) },
        ],
    }
}

inventory::submit! {
    Contribution::new(VOCABULARY, "planning/projections.vocabulary", provenance!(), &VocabularyContribution {
        domains: &["planning"],
        verbs: &["view", "rebuild"],
        capabilities: &[C::company(VIEW), C::company(REBUILD)],
        roles: &[
            RoleDefinition {
                code: "tenant_owner",
                name: "Tenant Owner",
                description: "Contributed system role; reconciled explicitly",
                grant_all: false,
                capabilities: &[VIEW, REBUILD],
            },
            RoleDefinition::staff(&[VIEW]),
        ],
        system_principals: &[],
    })
}

inventory::submit! {
    Contribution::new(SUBSCRIBERS, "planning/projections.inbound", provenance!(), &Subscriber {
        events: &[
            On { event: "commerce/sales.order_status_changed", versions: &[1, 2] },
            On { event: "commerce/sales.delivery_delivered", versions: &[1] },
            On { event: "commerce/sales.return_received", versions: &[1, 2] },
            On { event: "supply_chain/purchasing.order_approved", versions: &[1] },
            On { event: "supply_chain/purchasing.order_amended", versions: &[1] },
            On { event: "supply_chain/purchasing.order_status_changed", versions: &[1] },
            On { event: "supply_chain/receiving.goods_received", versions: &[1] },
            On { event: "supply_chain/receiving.receipt_reversed", versions: &[1] },
            On { event: "supply_chain/warehouse.shipment_shipped", versions: &[1] },
            On { event: "supply_chain/warehouse.receipt_received", versions: &[1] },
            On { event: "supply_chain/warehouse.order_closed", versions: &[1] },
            On { event: "factory/inventory.cost_posted", versions: &[1] },
            On { event: "factory/inventory.cost_reversed", versions: &[1] },
        ],
        handler: &ProjectionSubscriber,
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "planning/projections.list", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/projections",
        service: PAGES,
        operation: "projections",
        access: Access::Capability(VIEW),
        framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "planning/projections.item", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/projections/{item}",
        service: PAGES,
        operation: "item",
        access: Access::Capability(VIEW),
        framed: true,
    })
}

bilibi_menu::contribute!(
    "planning/projections",
    MenuItem::container("planning", "Planning")
        .icon("chart-bar")
        .order(56)
);
bilibi_menu::contribute!(
    "planning/projections",
    MenuItem::page(
        "planning.projections",
        "Projections",
        "/planning/projections"
    )
    .company_scoped()
    .under("planning")
    .requires(Requirement::Capability(VIEW))
    .order(10)
);
