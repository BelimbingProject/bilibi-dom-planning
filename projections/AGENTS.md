# Project agent memory

- Projections: every inbound event goes through the inbox fold in `src/project.rs` (`apply`), never straight into a projection table from a subscriber. The inbox is the replay source, so a write outside the fold cannot be rebuilt and silently diverges after `planning.projections.rebuild`.
