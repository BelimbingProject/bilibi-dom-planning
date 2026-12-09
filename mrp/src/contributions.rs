//! MRP registry contributions: the module descriptor with its migration and
//! services, the capability vocabulary, the two page routes and menu entries,
//! the page-write declaration, and Planning's own firming event.
use crate::{operations, web, Mrp, CANCEL, FIRM, FIRMED_EVENT, MODULE, PAGES, RUN, SERVICE, VIEW};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_events::{EventType, EVENTS};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{
        Access, CompanyScope, Method, PageWrites, Pending, Route, PAGE_WRITES, ROUTES,
    },
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;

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
            "base/menu", "base/module_registry", "base/ports", "base/tenancy",
            "base/ui", "core/company",
        ],
        migrations: &[
            ("planning-mrp-001-mrp", include_str!("../migrations/001-mrp.sql")),
        ],
        services: &[
            Service { id: SERVICE, factory: |services| {
                let mrp = Arc::new(Mrp::new(services.get(bilibi_ports::SERVICE)?, services.get(bilibi_events::SERVICE)?));
                operations::bind(mrp.clone())?;
                Ok(mrp)
            } },
            Service { id: PAGES, factory: |services| Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(web::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
            })))) },
        ],
    }
}

inventory::submit! {
    Contribution::new(VOCABULARY, "planning/mrp.vocabulary", provenance!(), &VocabularyContribution {
        domains: &["planning"],
        verbs: &["view", "run", "firm", "cancel"],
        capabilities: &[C::company(VIEW), C::company(RUN), C::company(FIRM), C::company(CANCEL)],
        roles: &[
            RoleDefinition {
                code: "tenant_owner",
                name: "Tenant Owner",
                description: "Contributed system role; reconciled explicitly",
                grant_all: false,
                capabilities: &[VIEW, RUN, FIRM, CANCEL],
            },
            RoleDefinition::staff(&[VIEW, RUN, FIRM, CANCEL]),
        ],
        system_principals: &[],
    })
}

inventory::submit! {
    Contribution::new(EVENTS, FIRMED_EVENT, provenance!(), &EventType { version: 1 })
}

inventory::submit! {
    Contribution::new(ROUTES, "planning/mrp.runs", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/mrp",
        service: PAGES,
        operation: "runs",
        access: Access::Capability(VIEW),
        framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "planning/mrp.run", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/mrp/{run}",
        service: PAGES,
        operation: "run",
        access: Access::Capability(VIEW),
        framed: true,
    })
}

// Every page write is one contract agents call too.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
        service: PAGES,
        contracts: &[
            ("run", "planning.mrp.run.create"),
            ("firm", "planning.mrp.planned_order.firm"),
            ("cancel", "planning.mrp.planned_order.cancel"),
            ("save_policy", "planning.mrp.policy.set"),
            ("remove_policy", "planning.mrp.policy.remove"),
        ],
        pending: Pending::None,
    })
}

bilibi_menu::contribute!(
    "planning/mrp",
    MenuItem::page("planning.mrp", "MRP", "/planning/mrp")
        .company_scoped()
        .under("planning")
        .requires(Requirement::Capability(VIEW))
        .order(20)
);
