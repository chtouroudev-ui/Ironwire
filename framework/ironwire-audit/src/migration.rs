//! The tables, and who may do what with them.

use crate::log::LOCK;
use ironwire_data::sea_orm::{DbBackend, Statement};
use ironwire_data::sea_orm_migration::prelude::*;
use std::time::Duration;

/// Creates the tables of the log. Add it to `Migrator::migrations`: `Box::new(AuditTables::new())`.
///
/// What it is given only counts when the migration runs for the first time. To change it later, write a
/// migration of your own.
pub struct AuditTables {
    keep: Option<Duration>,
    role: Option<String>,
}

impl AuditTables {
    /// All entries stay, for good.
    #[allow(clippy::new_without_default)]
    pub fn new() -> AuditTables {
        AuditTables { keep: None, role: None }
    }

    /// Deletes entries that are older. The database decides that: the role of the application can ask it to, and
    /// cannot delete anything that is younger.
    pub fn keep(mut self, time: Duration) -> AuditTables {
        self.keep = Some(time);
        self
    }

    /// Lets this role add to the log and read it, and no more. Give it the role that the application has, and run
    /// the migrations with another one. **Without two roles, the application can change the log**: a table belongs to
    /// who made it.
    ///
    /// # Panics
    ///
    /// If it cannot be the name of a role.
    pub fn for_role(mut self, name: &str) -> AuditTables {
        let is_good = !name.is_empty() && name.len() <= 63 && !name.contains(['"', '\0']);
        assert!(is_good, "{name:?} is no name of a role");
        self.role = Some(name.to_string());
        self
    }
}

impl MigrationName for AuditTables {
    fn name(&self) -> &str {
        "ironwire_audit_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for AuditTables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        let schema = Statement::from_string(DbBackend::Postgres, "SELECT quote_ident(current_schema())");
        let schema = db.query_one_raw(schema).await?.ok_or_else(|| DbErr::Custom("no schema".into()))?;
        let schema: String = schema.try_get_by_index(0)?;
        // A function with the rights of its owner names everything in full: whoever calls it could have a table
        // of the same name in front.
        let mut sql = TABLES.replace("{s}", &schema);
        if let Some(keep) = self.keep {
            sql.push_str(&FORGET.replace("{s}", &schema).replace("{keep}", &keep.as_secs().to_string()).replace("{lock}", &LOCK.to_string()));
        }
        if let Some(role) = &self.role {
            sql.push_str(&GRANTS.replace("{s}", &schema).replace("{role}", role));
            if self.keep.is_some() {
                sql.push_str(&format!("GRANT EXECUTE ON FUNCTION {schema}.audit_forget() TO \"{role}\";"));
            }
        }
        db.execute_unprepared(&sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE audit_log, audit_waiting, audit_chain, audit_forgotten;
            DROP FUNCTION IF EXISTS audit_forget(); DROP FUNCTION audit_new(); DROP FUNCTION audit_wait(); DROP FUNCTION audit_refuse()";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

const TABLES: &str = r#"
CREATE TABLE {s}.audit_log (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- For applications with several customers: whose entry it is. Empty in all others.
    tenant text NOT NULL DEFAULT '',
    at timestamptz NOT NULL DEFAULT clock_timestamp(),
    -- Who says who the actor is. Empty for the application itself.
    issuer text NOT NULL,
    actor text NOT NULL,
    -- What they came through, such as `http`, `mcp` or the name of a job.
    via text NOT NULL,
    action text NOT NULL,
    -- What was changed: a kind of thing, and which one.
    kind text NOT NULL,
    item text NOT NULL,
    request text NOT NULL,
    -- JSON.
    changes text NOT NULL
);
CREATE INDEX audit_log_item ON {s}.audit_log (tenant, kind, item, id);
CREATE INDEX audit_log_actor ON {s}.audit_log (tenant, issuer, actor, id);
-- Entries that are not in the chain yet.
CREATE TABLE {s}.audit_waiting (id bigint PRIMARY KEY);
CREATE TABLE {s}.audit_chain (
    tenant text NOT NULL,
    position bigint NOT NULL,
    entry bigint NOT NULL UNIQUE,
    hash bytea NOT NULL,
    PRIMARY KEY (tenant, position)
);
-- Up to where a chain was deleted, since it was too old, and the hash that it had there.
CREATE TABLE {s}.audit_forgotten (tenant text PRIMARY KEY, position bigint NOT NULL, hash bytea NOT NULL);

-- The time is that of the database, whatever the application says.
CREATE FUNCTION {s}.audit_new() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $f$
BEGIN
    NEW.at := clock_timestamp();
    RETURN NEW;
END $f$;
CREATE TRIGGER audit_new BEFORE INSERT ON {s}.audit_log FOR EACH ROW EXECUTE FUNCTION {s}.audit_new();
CREATE FUNCTION {s}.audit_wait() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $f$
BEGIN
    INSERT INTO {s}.audit_waiting (id) VALUES (NEW.id);
    RETURN NULL;
END $f$;
CREATE TRIGGER audit_wait AFTER INSERT ON {s}.audit_log FOR EACH ROW EXECUTE FUNCTION {s}.audit_wait();

-- Against mistakes. Who may change the table can also take these away.
CREATE FUNCTION {s}.audit_refuse() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $f$
BEGIN
    IF current_setting('ironwire.audit_forgets', true) = 'yes' AND TG_OP = 'DELETE' THEN
        RETURN NULL;
    END IF;
    RAISE EXCEPTION '% of %: entries are added to it, and never changed', TG_OP, TG_TABLE_NAME;
END $f$;
CREATE TRIGGER audit_refuse BEFORE UPDATE OR DELETE OR TRUNCATE ON {s}.audit_log
    FOR EACH STATEMENT EXECUTE FUNCTION {s}.audit_refuse();
CREATE TRIGGER audit_refuse BEFORE UPDATE OR DELETE OR TRUNCATE ON {s}.audit_chain
    FOR EACH STATEMENT EXECUTE FUNCTION {s}.audit_refuse();
"#;

const FORGET: &str = r#"
-- Deletes up to 10,000 entries of each tenant that are too old, and says how many. Only a beginning of a chain goes.
CREATE FUNCTION {s}.audit_forget() RETURNS bigint LANGUAGE plpgsql SECURITY DEFINER
SET search_path = pg_catalog, pg_temp AS $f$
DECLARE
    whose text;
    until bigint;
    gone bigint;
    total bigint := 0;
BEGIN
    -- As `Audit::start`, which adds to the chain.
    PERFORM pg_advisory_xact_lock({lock});
    PERFORM set_config('ironwire.audit_forgets', 'yes', true);
    FOR whose IN SELECT DISTINCT tenant FROM {s}.audit_chain LOOP
        SELECT max(position) FILTER (WHERE is_old) INTO until FROM (
            SELECT position, bool_and(at < clock_timestamp() - make_interval(secs => {keep})) OVER (ORDER BY position) AS is_old
            FROM (SELECT * FROM {s}.audit_chain WHERE tenant = whose ORDER BY position LIMIT 10000) AS first
            JOIN {s}.audit_log ON id = entry) AS old;
        CONTINUE WHEN until IS NULL;
        INSERT INTO {s}.audit_forgotten SELECT tenant, position, hash FROM {s}.audit_chain
            WHERE tenant = whose AND position = until
            ON CONFLICT (tenant) DO UPDATE SET position = excluded.position, hash = excluded.hash;
        DELETE FROM {s}.audit_log WHERE id IN
            (SELECT entry FROM {s}.audit_chain WHERE tenant = whose AND position <= until);
        DELETE FROM {s}.audit_chain WHERE tenant = whose AND position <= until;
        GET DIAGNOSTICS gone = ROW_COUNT;
        total := total + gone;
    END LOOP;
    PERFORM set_config('ironwire.audit_forgets', '', true);
    RETURN total;
END $f$;
REVOKE EXECUTE ON FUNCTION {s}.audit_forget() FROM PUBLIC;
"#;

const GRANTS: &str = r#"
GRANT USAGE ON SCHEMA {s} TO "{role}";
REVOKE ALL ON {s}.audit_log, {s}.audit_waiting, {s}.audit_chain, {s}.audit_forgotten FROM "{role}";
GRANT SELECT, INSERT ON {s}.audit_log, {s}.audit_chain TO "{role}";
GRANT SELECT, DELETE ON {s}.audit_waiting TO "{role}";
GRANT SELECT ON {s}.audit_forgotten TO "{role}";
"#;
