//! Sequencing registry contributions: the module descriptor with its
//! migration and services, the capability vocabulary, the two page routes and
//! menu entries, and the page-write declaration.
use crate::{operations, web, Sequencing, FIRM, MODULE, PAGES, RUN, SERVICE, VIEW};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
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
            "base/agent_api", "base/authz", "base/database", "base/menu",
            "base/module_registry", "base/tenancy", "base/ui", "core/company",
            "planning/mrp", "planning/projections",
        ],
        migrations: &[
            ("planning-sequencing-001-sequencing", include_str!("../migrations/001-sequencing.sql")),
            ("planning-sequencing-002-job-minutes", include_str!("../migrations/002-job-minutes.sql")),
        ],
        services: &[
            Service { id: SERVICE, factory: |_services| {
                operations::bind(Arc::new(Sequencing::new()))?;
                Ok(Arc::new(Sequencing::new()))
            } },
            Service { id: PAGES, factory: |services| Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(Arc::new(web::Pages {
                contracts: services.get(bilibi_agent_api::page::SERVICE)?,
            })))) },
        ],
    }
}

inventory::submit! {
    Contribution::new(VOCABULARY, "planning/sequencing.vocabulary", provenance!(), &VocabularyContribution {
        domains: &["planning"],
        verbs: &["view", "run", "firm"],
        capabilities: &[C::company(VIEW), C::company(RUN), C::company(FIRM)],
        roles: &[
            RoleDefinition {
                code: "tenant_owner",
                name: "Tenant Owner",
                description: "Contributed system role; reconciled explicitly",
                grant_all: false,
                capabilities: &[VIEW, RUN, FIRM],
            },
            RoleDefinition::staff(&[VIEW, RUN, FIRM]),
        ],
        system_principals: &[],
    })
}

inventory::submit! {
    Contribution::new(ROUTES, "planning/sequencing.schedules", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/sequencing",
        service: PAGES,
        operation: "schedules",
        access: Access::Capability(VIEW),
        framed: true,
    })
}
inventory::submit! {
    Contribution::new(ROUTES, "planning/sequencing.schedule", provenance!(), &Route {
        company_scope: CompanyScope::Company,
        method: Method::Get,
        path: "/planning/sequencing/{schedule}",
        service: PAGES,
        operation: "schedule",
        access: Access::Capability(VIEW),
        framed: true,
    })
}

// Every page write is one contract agents call too.
inventory::submit! {
    Contribution::new(PAGE_WRITES, PAGES, provenance!(), &PageWrites {
        service: PAGES,
        contracts: &[
            ("schedule", "planning.sequencing.schedule.create"),
            ("machine", "planning.sequencing.machine.set"),
            ("calendar", "planning.sequencing.calendar.set"),
            ("attribute", "planning.sequencing.attribute.set"),
            ("changeover", "planning.sequencing.changeover.set"),
            ("changeover_remove", "planning.sequencing.changeover.remove"),
            ("firm", "planning.sequencing.job.firm"),
            ("unfirm", "planning.sequencing.job.unfirm"),
        ],
        pending: Pending::None,
    })
}

bilibi_menu::contribute!(
    "planning/sequencing",
    MenuItem::page("planning.sequencing", "Sequencing", "/planning/sequencing")
        .company_scoped()
        .under("planning")
        .requires(Requirement::Capability(VIEW))
        .order(30)
);
