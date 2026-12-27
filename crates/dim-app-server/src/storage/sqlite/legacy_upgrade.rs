use super::*;

pub(in crate::storage) fn upgrade_legacy_to_v61(
    connection: &Connection,
    actual: &[(String, String)],
    version: u32,
    real_db_path: &Path,
) -> Result<()> {
    let legacy_entries: Vec<(&str, &str)> = SCHEMA
        .iter()
        .map(|(name, sql)| {
            let sql = LEGACY_V61_OVERRIDES
                .iter()
                .find(|(override_name, _)| override_name == name)
                .map_or(*sql, |(_, override_sql)| *override_sql);
            (*name, sql)
        })
        .chain(super::super::text::LEGACY_SCHEMA_V61.iter().copied())
        .chain(super::super::members::SCHEMA.iter().copied())
        .chain(super::super::arrays::LEGACY_SCHEMA_V61.iter().copied())
        .chain(super::super::identities::LEGACY_SCHEMA_V61.iter().copied())
        .chain(LEGACY_INDEXES.iter().map(|&(name, sql, _, _)| (name, sql)))
        .collect();
    connection
        .execute_batch("DROP TABLE agent_store_format")
        .map_err(storage)?;
    connection
        .execute_batch(&format_table(LEGACY_V61_FORMAT))
        .map_err(storage)?;
    let resume = matches!(version, 42..=44) && same_schema(actual, resume_schema(version));
    let upgrade_from = if version >= 37
        && !actual
            .iter()
            .any(|(name, _)| name == "timeline_member_nodes")
    {
        36
    } else {
        version
    };
    let violations_before = violations(connection).map_err(storage)?;
    for (from, added) in UPGRADES.iter().filter(|(from, _)| *from >= upgrade_from) {
        if *from == 49 {
            super::super::image_upgrade::upgrade(connection, real_db_path)?;
        }
        if *from == 26 {
            connection.execute_batch(V27_COLUMNS).map_err(storage)?;
        }
        if *from == 29 {
            connection.execute_batch(V30_COLUMNS).map_err(storage)?;
        }
        if *from == 44
            && actual.iter().any(|(name, sql)| {
                name == "worktree_directories" && sql == WORKTREE_DIRECTORIES_BEFORE_V45
            })
        {
            connection.execute_batch(V45_COLUMNS).map_err(storage)?;
        }
        if *from == 54
            && actual.iter().any(|(name, sql)| {
                name == "session_worktrees" && sql == SESSION_WORKTREES_BEFORE_V55
            })
        {
            connection.execute_batch(V55_COLUMNS).map_err(storage)?;
        }
        if *from == 30 {
            connection.execute_batch(V31_COLUMNS).map_err(storage)?;
            let keys = |list: &[&str]| {
                list.iter()
                    .map(|key| format!("'{key}'"))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            connection
                .execute_batch(&format!(
                    "UPDATE timeline_events SET context_render=1 WHERE kind IN ({});",
                    keys(dim_agent_types::CONTEXT_RENDER_KEYS)
                ))
                .map_err(storage)?;
            connection
                .execute_batch(&format!(
                    "UPDATE timeline_events SET context_state=1 WHERE kind IN ({});",
                    keys(dim_agent_types::CONTEXT_STATE_KEYS)
                ))
                .map_err(storage)?;
        }
        if *from == 31 && version == 31 {
            connection
                .execute_batch(
                    "DROP INDEX timeline_events_render; DROP INDEX timeline_events_state",
                )
                .map_err(storage)?;
        }
        for (_, sql) in legacy_entries
            .iter()
            .filter(|(name, _)| added.contains(name))
            .filter(|(name, _)| !(*from == 51 && *name == "provider_models_by_position"))
            .filter(|(name, _)| !(resume && *name == "timeline_events_branch_interrupts"))
        {
            connection.execute_batch(sql).map_err(storage)?;
        }
        if *from == 22 {
            super::super::catalog::backfill(connection)?;
        }
        if *from == 40
            && actual
                .iter()
                .any(|(name, sql)| name == "session_owners" && sql == SESSION_OWNERS_BEFORE_V38)
        {
            connection
                .execute_batch(V38_SESSION_OWNERS)
                .map_err(storage)?;
        }
        if *from == 36 {
            super::super::members::backfill(connection)?;
        }
        if *from == 37 && upgrade_from >= 36 {
            for (name, sql) in LEGACY_V61_OVERRIDES.iter().filter(|(name, _)| {
                matches!(
                    *name,
                    "timeline_events_requests" | "timeline_events_inputs" | "timeline_events_users"
                )
            }) {
                connection
                    .execute_batch(&format!("DROP INDEX {name}; {sql}"))
                    .map_err(storage)?;
            }
        }
        if *from == 39 && upgrade_from >= 37 {
            super::super::members::backfill_v40(connection)?;
        }
        if *from == 46 && !resume {
            for (_, sql) in LEGACY_DERIVED_INDEXES {
                connection.execute_batch(sql).map_err(storage)?;
            }
            super::super::members::backfill_v42(connection)?;
        }
        if *from == 51 {
            if upgrade_from == 51 {
                connection.execute_batch("DROP TRIGGER provider_models_insert; DROP TRIGGER provider_models_update; DROP TABLE provider_query_records; DROP TABLE provider_models; ALTER TABLE provider_bundle ADD COLUMN attempted INTEGER NOT NULL DEFAULT 0; ALTER TABLE provider_bundle ADD COLUMN naming_revision TEXT NOT NULL DEFAULT '';  ALTER TABLE provider_catalog_revision ADD COLUMN activation INTEGER NOT NULL DEFAULT 0;").map_err(storage)?;
                for (_, sql) in SCHEMA.iter().filter(|(name, _)| {
                    matches!(*name, "provider_models" | "provider_models_by_model")
                }) {
                    connection.execute_batch(sql).map_err(storage)?;
                }
                for table in ["provider_bundle", "provider_catalog_revision"] {
                    connection
                        .execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_old"))
                        .map_err(storage)?;
                    connection
                        .execute_batch(SCHEMA.iter().find(|(name, _)| *name == table).unwrap().1)
                        .map_err(storage)?;
                    connection
                        .execute_batch(&format!(
                            "INSERT INTO {table} SELECT * FROM {table}_old; DROP TABLE {table}_old"
                        ))
                        .map_err(storage)?;
                }
            }
            connection
                .execute_batch(
                    SCHEMA
                        .iter()
                        .find(|(name, _)| *name == "provider_models_by_position")
                        .unwrap()
                        .1,
                )
                .map_err(storage)?;
            crate::provider::persistence::migrate(connection)?;
        }
        if *from == 38 {
            super::super::arrays::backfill_legacy(connection)?;
        }
        if *from == 41 || *from == 42 && version == 42 && resume {
            connection
                .execute_batch(V42_AGENT_SESSIONS)
                .map_err(storage)?;
        }
        if *from == 24 {
            connection
                .execute_batch("DROP INDEX timeline_events_by_end")
                .map_err(storage)?;
        }
        if *from == 60 {
            connection
                .execute_batch(
                    "DROP INDEX timeline_events_positions;
DROP INDEX timeline_tool_use_starts;
DROP INDEX IF EXISTS timeline_history_anchors;
DROP INDEX IF EXISTS timeline_policy_turns;",
                )
                .map_err(storage)?;
        }
        if *from == 25 {
            crate::provider::rewrite_stored_limits(connection)?;
        }
        if *from == 33 {
            super::super::catalog::backfill(connection)?;
        }
    }
    connection
        .execute(
            "INSERT INTO agent_store_format VALUES (?1)",
            [LEGACY_V61_FORMAT],
        )
        .map_err(storage)?;
    if known_format(&schema(connection)?, Some(i64::from(LEGACY_V61_FORMAT)))
        != Some(LEGACY_V61_FORMAT)
    {
        return Err(storage(
            "staged legacy native store has an unexpected v61 schema",
        ));
    }
    if let Some((table, parent, before, after)) =
        grew(violations(connection).map_err(storage)?, &violations_before)
    {
        return Err(storage(format!(
            "the staged store for {} holds {after} rows of {table} that name no {parent}, against {before} before legacy staging; the database was preserved",
            real_db_path.display()
        )));
    }
    Ok(())
}
