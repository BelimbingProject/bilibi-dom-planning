//! The MRP engine: one multi-level BOM explosion over a snapshot of Planning's
//! own facts. It is pure (no database, no clock): the caller loads a
//! [`Snapshot`] and stores the [`Plan`] it returns, so the same inputs always
//! produce the same plan and a run can be repeated exactly.
//!
//! Requirements flow top-down by low-level code, so an item is planned once,
//! after every parent that needs it. At each item the engine nets on hand and
//! open supply, adds safety stock, applies the item's lot size and minimum, and
//! offsets the order start by its lead time. A batch order explodes its BOM
//! lines into the next level; an item with no BOM is reported, never silently
//! treated as having zero components.
use jiff::civil::Date;
use rust_decimal::{Decimal, RoundingStrategy};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// The most items one run plans; a larger explosion is cut and reported.
pub const MAX_ITEMS: usize = 500;
/// The deepest BOM level one run explodes.
pub const MAX_LEVEL: i32 = 20;

/// Where a planned order is expected to come from.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OrderSource {
    /// Make when the item has BOM lines, buy when it has none.
    #[default]
    Auto,
    /// A manufacturing batch.
    Make,
    /// A purchase order.
    Buy,
    /// A transfer from another company.
    Transfer,
}

impl OrderSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Make => "make",
            Self::Buy => "buy",
            Self::Transfer => "transfer",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "make" => Some(Self::Make),
            "buy" => Some(Self::Buy),
            "transfer" => Some(Self::Transfer),
            _ => None,
        }
    }

    /// The order kind a resolved source creates.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Transfer => "transfer",
            Self::Buy => "purchase",
            _ => "batch",
        }
    }
}

/// One item's planning policy. A missing item row uses the run's defaults.
#[derive(Clone, Debug, Default)]
pub struct Policy {
    pub source: OrderSource,
    pub lead_time_days: i32,
    pub lot_size: Decimal,
    pub minimum_order_quantity: Decimal,
    pub safety_stock: Decimal,
    pub from_company_id: Option<i64>,
}

/// A quantity against an item, from demand, supply or the stock ledger.
#[derive(Clone, Debug)]
pub struct ItemQuantity {
    pub item_ref: String,
    pub quantity: Decimal,
}

/// One BOM line, from the Planning BOM input.
#[derive(Clone, Debug)]
pub struct BomLine {
    pub parent_item_ref: String,
    pub component_item_ref: String,
    pub quantity: Decimal,
}

/// Everything one run reads: Planning's own projections and its policies.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub as_of: Date,
    pub horizon_days: i32,
    pub item_filter: String,
    pub demand: Vec<ItemQuantity>,
    pub supply: Vec<ItemQuantity>,
    pub stock: Vec<ItemQuantity>,
    pub bom: Vec<BomLine>,
    pub policies: BTreeMap<String, Policy>,
    pub defaults: Policy,
}

/// A planned order the run proposes.
#[derive(Clone, Debug)]
pub struct PlannedOrder {
    pub item_ref: String,
    pub kind: &'static str,
    pub quantity: Decimal,
    pub need_date: Date,
    pub start_date: Date,
    pub lead_time_days: i32,
    pub from_company_id: Option<i64>,
}

/// One item's calculation, kept even when nothing is planned.
#[derive(Clone, Debug)]
pub struct PlanLine {
    pub level: i32,
    pub item_ref: String,
    pub source: OrderSource,
    pub gross: Decimal,
    pub on_hand: Decimal,
    pub supply: Decimal,
    pub safety_stock: Decimal,
    pub net: Decimal,
    pub planned: Decimal,
    pub order: Option<PlannedOrder>,
}

/// Something a planner must know about a run that is not a quantity.
#[derive(Clone, Debug)]
pub struct Message {
    pub item_ref: String,
    pub level: i32,
    pub kind: &'static str,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub lines: Vec<PlanLine>,
    pub messages: Vec<Message>,
}

#[derive(Clone, Debug)]
struct Requirement {
    quantity: Decimal,
    need_date: Date,
}

fn add_days(date: Date, days: i32) -> Date {
    date.checked_add(jiff::Span::new().days(i64::from(days)))
        .unwrap_or(date)
}

fn lot(policy: &Policy, net: Decimal) -> Decimal {
    if net <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let mut quantity = net;
    if policy.lot_size > Decimal::ZERO {
        quantity = (net / policy.lot_size).ceil() * policy.lot_size;
    }
    // Match PostgreSQL numeric(24, 6) when it stores the net requirement.
    quantity
        .max(policy.minimum_order_quantity)
        .round_dp_with_strategy(6, RoundingStrategy::MidpointAwayFromZero)
}

fn levels(
    bom: &BTreeMap<&str, Vec<&BomLine>>,
    items: &BTreeSet<&str>,
) -> (BTreeMap<String, i32>, BTreeSet<String>) {
    let names: Vec<&str> = items.iter().copied().collect();
    let index: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(at, name)| (*name, at))
        .collect();
    let mut edges = vec![Vec::new(); names.len()];
    let mut reverse = vec![Vec::new(); names.len()];
    for (parent, lines) in bom {
        let Some(&from) = index.get(*parent) else {
            continue;
        };
        for line in lines {
            let Some(&to) = index.get(line.component_item_ref.as_str()) else {
                continue;
            };
            edges[from].push(to);
            reverse[to].push(from);
        }
    }

    // Kosaraju: finish order on the graph, then the reverse graph in reverse
    // finish order gives the strongly connected components.
    let mut seen = vec![false; names.len()];
    let mut order = Vec::with_capacity(names.len());
    for start in 0..names.len() {
        if seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![(start, 0usize)];
        while let Some(&(at, next)) = stack.last() {
            if next < edges[at].len() {
                let child = edges[at][next];
                stack.last_mut().expect("stack is not empty").1 += 1;
                if !seen[child] {
                    seen[child] = true;
                    stack.push((child, 0));
                }
            } else {
                order.push(at);
                stack.pop();
            }
        }
    }
    let mut component = vec![usize::MAX; names.len()];
    let mut components: Vec<Vec<usize>> = Vec::new();
    for &start in order.iter().rev() {
        if component[start] != usize::MAX {
            continue;
        }
        let id = components.len();
        component[start] = id;
        let mut members = Vec::new();
        let mut stack = vec![start];
        while let Some(at) = stack.pop() {
            members.push(at);
            for &parent in &reverse[at] {
                if component[parent] == usize::MAX {
                    component[parent] = id;
                    stack.push(parent);
                }
            }
        }
        components.push(members);
    }

    // The condensation is a DAG; its longest path is each item's level. A
    // component with more than one member (or a self edge) is a real cycle.
    let mut component_edges = vec![Vec::new(); components.len()];
    let mut indegree = vec![0usize; components.len()];
    for (from, children) in edges.iter().enumerate() {
        for &to in children {
            let (from, to) = (component[from], component[to]);
            if from != to {
                component_edges[from].push(to);
                indegree[to] += 1;
            }
        }
    }
    let mut component_level = vec![0i32; components.len()];
    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter(|(_, count)| **count == 0)
        .map(|(at, _)| at)
        .collect();
    while let Some(at) = queue.pop_front() {
        for &child in &component_edges[at] {
            component_level[child] = component_level[child].max(component_level[at] + 1);
            indegree[child] -= 1;
            if indegree[child] == 0 {
                queue.push_back(child);
            }
        }
    }

    let mut cyclic = BTreeSet::new();
    for members in &components {
        if members.len() > 1 {
            for &at in members {
                cyclic.insert(names[at].to_owned());
            }
        }
    }
    for (at, children) in edges.iter().enumerate() {
        if children.contains(&at) {
            cyclic.insert(names[at].to_owned());
        }
    }
    let level = names
        .iter()
        .enumerate()
        .map(|(at, name)| ((*name).to_owned(), component_level[component[at]]))
        .collect();
    (level, cyclic)
}

/// Explodes the snapshot into planned orders, lines and messages.
pub fn plan(snapshot: &Snapshot) -> Plan {
    let mut plan = Plan::default();
    let mut bom: BTreeMap<&str, Vec<&BomLine>> = BTreeMap::new();
    let mut items: BTreeSet<&str> = BTreeSet::new();
    for line in &snapshot.bom {
        bom.entry(line.parent_item_ref.as_str())
            .or_default()
            .push(line);
        items.insert(line.parent_item_ref.as_str());
        items.insert(line.component_item_ref.as_str());
    }
    for requirement in &snapshot.demand {
        items.insert(requirement.item_ref.as_str());
    }
    for item in snapshot.policies.keys() {
        items.insert(item.as_str());
    }
    let (mut level, cyclic) = levels(&bom, &items);

    // Items deeper than the limit are cut at the deepest level the run plans.
    // Cyclic items are cut too, so nothing can land after they were planned.
    for value in level.values_mut() {
        if *value > MAX_LEVEL {
            *value = MAX_LEVEL;
        }
    }
    for item in &cyclic {
        level.insert(item.clone(), MAX_LEVEL);
    }
    for item in &cyclic {
        plan.messages.push(Message {
            item_ref: item.clone(),
            level: level.get(item).copied().unwrap_or(0),
            kind: "bom_cycle",
            text: format!(
                "The BOM for {item} loops back to itself. The loop was cut at level {MAX_LEVEL} so the run ends; fix the BOM lines."
            ),
        });
    }

    let on_hand: BTreeMap<&str, Decimal> = sum_by_item(&snapshot.stock);
    let supply: BTreeMap<&str, Decimal> = sum_by_item(&snapshot.supply);

    let mut requirements: BTreeMap<String, Requirement> = BTreeMap::new();
    let due = add_days(snapshot.as_of, snapshot.horizon_days);
    let filter = snapshot.item_filter.trim();
    for line in &snapshot.demand {
        if line.quantity <= Decimal::ZERO {
            continue;
        }
        if !filter.is_empty() && line.item_ref != filter {
            continue;
        }
        add_requirement(&mut requirements, &line.item_ref, line.quantity, due);
    }
    for item in snapshot.policies.keys() {
        add_requirement(&mut requirements, item, Decimal::ZERO, due);
    }

    let mut by_level: BTreeMap<i32, Vec<&str>> = BTreeMap::new();
    for (item, at) in &level {
        by_level.entry(*at).or_default().push(item.as_str());
    }
    let mut processed = 0usize;
    'levels: for at in 0..=MAX_LEVEL {
        let Some(entries) = by_level.get(&at) else {
            continue;
        };
        for item in entries {
            let Some(requirement) = requirements.get(*item).cloned() else {
                continue;
            };
            if processed >= MAX_ITEMS {
                plan.messages.push(Message {
                    item_ref: (*item).to_owned(),
                    level: at,
                    kind: "item_limit",
                    text: format!(
                        "The run reached {MAX_ITEMS} items and stopped planning; narrow it with an item filter."
                    ),
                });
                break 'levels;
            }
            processed += 1;
            let policy = snapshot
                .policies
                .get(*item)
                .cloned()
                .unwrap_or_else(|| snapshot.defaults.clone());
            let has_bom = bom.contains_key(item);
            let source = match policy.source {
                OrderSource::Auto if has_bom => OrderSource::Make,
                OrderSource::Auto => OrderSource::Buy,
                other => other,
            };
            let stock = on_hand.get(*item).copied().unwrap_or_default();
            let open_supply = supply.get(*item).copied().unwrap_or_default();
            let net = (requirement.quantity + policy.safety_stock - stock - open_supply)
                .max(Decimal::ZERO);
            let planned = lot(&policy, net);
            if net > Decimal::ZERO && planned == Decimal::ZERO {
                plan.messages.push(Message {
                    item_ref: (*item).to_owned(),
                    level: at,
                    kind: "quantity_precision",
                    text: format!(
                        "The net requirement for {item} is {} but it rounds to zero at six decimal places, so no order was planned.",
                        net.normalize()
                    ),
                });
            }
            let start_date = add_days(requirement.need_date, -policy.lead_time_days);
            let mut order = None;
            if planned > Decimal::ZERO {
                order = Some(PlannedOrder {
                    item_ref: (*item).to_owned(),
                    kind: source.kind(),
                    quantity: planned,
                    need_date: requirement.need_date,
                    start_date,
                    lead_time_days: policy.lead_time_days,
                    from_company_id: policy.from_company_id,
                });
            }
            if source == OrderSource::Make && planned > Decimal::ZERO && !cyclic.contains(*item) {
                match bom.get(item) {
                    None => plan.messages.push(Message {
                        item_ref: (*item).to_owned(),
                        level: at,
                        kind: "no_bom",
                        text: format!(
                            "No BOM is projected for {item}, so its planned batch of {} is not exploded into components. Factory publishes no formula change event yet; until it does, Planning cannot see this item's components.",
                            planned.normalize()
                        ),
                    }),
                    Some(_lines) if at >= MAX_LEVEL => {
                        plan.messages.push(Message {
                            item_ref: (*item).to_owned(),
                            level: at,
                            kind: "depth_limit",
                            text: format!(
                                "The BOM under {item} is deeper than {MAX_LEVEL} levels; it was not exploded further."
                            ),
                        });
                    }
                    Some(lines) => {
                        for line in lines.iter() {
                            if let Some(quantity) = planned.checked_mul(line.quantity) {
                                add_requirement(
                                    &mut requirements,
                                    &line.component_item_ref,
                                    quantity,
                                    start_date,
                                );
                            } else {
                                plan.messages.push(Message {
                                    item_ref: line.component_item_ref.clone(),
                                    level: at + 1,
                                    kind: "quantity_precision",
                                    text: format!(
                                        "The quantity of {} on the BOM for {item} was too large to include.",
                                        line.component_item_ref
                                    ),
                                });
                            }
                        }
                    }
                }
            }
            plan.lines.push(PlanLine {
                level: at,
                item_ref: (*item).to_owned(),
                source,
                gross: requirement.quantity,
                on_hand: stock,
                supply: open_supply,
                safety_stock: policy.safety_stock,
                net,
                planned,
                order,
            });
        }
    }
    plan.lines
        .sort_by(|a, b| (a.level, &a.item_ref).cmp(&(b.level, &b.item_ref)));
    plan
}

fn add_requirement(
    requirements: &mut BTreeMap<String, Requirement>,
    item: &str,
    quantity: Decimal,
    need_date: Date,
) {
    match requirements.get_mut(item) {
        Some(existing) => {
            existing.quantity += quantity;
            if need_date < existing.need_date {
                existing.need_date = need_date;
            }
        }
        None => {
            requirements.insert(
                item.to_owned(),
                Requirement {
                    quantity,
                    need_date,
                },
            );
        }
    }
}

fn sum_by_item(lines: &[ItemQuantity]) -> BTreeMap<&str, Decimal> {
    let mut sums: BTreeMap<&str, Decimal> = BTreeMap::new();
    for line in lines {
        *sums.entry(line.item_ref.as_str()).or_default() += line.quantity;
    }
    sums
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lot_for_lot_rounds_like_the_stored_net() {
        let policy = Policy::default();
        for whole in [0, 1] {
            let net = Decimal::from(whole) + Decimal::new(5, 7);
            assert_eq!(lot(&policy, net), Decimal::from(whole) + Decimal::new(1, 6));
        }
        assert_eq!(lot(&policy, Decimal::new(4, 7)), Decimal::ZERO);
    }

    #[test]
    fn overflow_identifies_the_component_and_keeps_its_siblings() {
        let component = |item: &str, quantity| BomLine {
            parent_item_ref: "parent".into(),
            component_item_ref: item.into(),
            quantity,
        };
        let quantity = Decimal::from(9_000_000_000_000_000_i64);
        let result = plan(&Snapshot {
            demand: vec![ItemQuantity {
                item_ref: "parent".into(),
                quantity,
            }],
            bom: vec![
                component("large", Decimal::from(9_000_000_000_000_i64)),
                component("small", Decimal::ONE),
            ],
            ..Snapshot::default()
        });
        assert!(result
            .messages
            .iter()
            .any(|m| { m.item_ref == "large" && m.kind == "quantity_precision" && m.level == 1 }));
        assert!(result
            .lines
            .iter()
            .any(|line| { line.item_ref == "small" && line.planned == quantity }));
    }
}
