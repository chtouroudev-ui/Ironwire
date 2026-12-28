//! The tables, and who may do what with them.

use crate::entry::{MOST, MOST_NAME};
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

    /// Lets entries go that are older, both by their time and by when they were chained. The database sees to it: the
    /// role of the application can ask it to, and cannot delete anything that is younger. `Audit::keep` asks.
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
        let numbers = |sql: &str| {
            let sql = sql.replace("{s}", &schema).replace("{lock}", &LOCK.to_string());
            sql.replace("{most}", &MOST.to_string()).replace("{most_name}", &MOST_NAME.to_string())
        };
        let mut sql = numbers(TABLES);
        if let Some(keep) = self.keep {
            sql.push_str(&numbers(FORGET).replace("{keep}", &keep.as_secs().to_string()));
        }
        if let Some(role) = &self.role {
            sql.push_str(&GRANTS.replace("{s}", &schema).replace("{role}", role));
            if self.keep.is_some() {
                sql.push_str(&format!("GRANT EXECUTE ON FUNCTION {schema}.audit_forget(text, bigint, timestamptz, bytea) TO \"{role}\";"));
            }
        }
        db.execute_unprepared(&sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "DROP TABLE audit_log, audit_waiting, audit_chain, audit_forgotten;
            DROP FUNCTION IF EXISTS audit_forget(text, bigint, timestamptz, bytea);
            DROP FUNCTION audit_link(text[], bigint[], bigint[], timestamptz[], bytea[]); DROP FUNCTION audit_new(); DROP FUNCTION audit_wait(); DROP FUNCTION audit_refuse()";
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
    changes text NOT NULL,
    -- `Audit::record` refuses these with a better message. An endless one would take the memory of who chains it.
    CONSTRAINT audit_log_is_short CHECK (octet_length(changes) <= {most} AND greatest(octet_length(tenant),
        octet_length(issuer), octet_length(actor), octet_length(via), octet_length(action), octet_length(kind),
        octet_length(item), octet_length(request)) <= {most_name})
);
CREATE INDEX audit_log_item ON {s}.audit_log (tenant, kind, item, id);
CREATE INDEX audit_log_actor ON {s}.audit_log (tenant, issuer, actor, id);
-- Entries that are not in the chain yet.
CREATE TABLE {s}.audit_waiting (id bigint PRIMARY KEY);
CREATE TABLE {s}.audit_chain (
    tenant text NOT NULL,
    position bigint NOT NULL CHECK (position > 0),
    entry bigint NOT NULL UNIQUE,
    -- When it came here, by the clock of the application.
    chained timestamptz NOT NULL,
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    PRIMARY KEY (tenant, position)
);
-- Up to where a chain was deleted, since it was too old, the hash that it had there, and when that was. The last one is a
-- hash of all that, made with the key: without it, a chain that begins later was cut.
CREATE TABLE {s}.audit_forgotten (
    tenant text PRIMARY KEY,
    position bigint NOT NULL CHECK (position > 0),
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    at timestamptz NOT NULL,
    mac bytea NOT NULL CHECK (octet_length(mac) = 32)
);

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

-- Gives new entries their places in the chains. The application can do that only with this: each entry that waits gets
-- the next place in the chain of its own tenant, or nothing happens. That the hashes are right is for `verify` to see.
CREATE FUNCTION {s}.audit_link(tenants text[], positions bigint[], entries bigint[], times timestamptz[], hashes bytea[])
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
-- Row by row, by index: a table that has just grown looks small, and would be read as a whole each time.
SET enable_seqscan = off SET enable_hashjoin = off SET enable_mergejoin = off AS $f$
BEGIN
    PERFORM pg_advisory_xact_lock({lock});
    IF EXISTS (
        SELECT FROM unnest(tenants, entries) AS new (tenant, entry)
        LEFT JOIN {s}.audit_waiting AS waiting ON waiting.id = new.entry LEFT JOIN {s}.audit_log AS log ON log.id = new.entry
        WHERE waiting.id IS NULL OR log.tenant IS DISTINCT FROM new.tenant
    ) THEN
        RAISE EXCEPTION 'audit_link: an entry does not wait, or is that of another tenant';
    END IF;
    IF EXISTS (
        SELECT FROM (
            SELECT tenant, min(position) AS first, max(position) AS last, count(*) AS count
            FROM unnest(tenants, positions) AS it (tenant, position) GROUP BY tenant
        ) AS new
        WHERE last - first + 1 <> count OR first <> 1 + coalesce(
            (SELECT max(position) FROM {s}.audit_chain AS chain WHERE chain.tenant = new.tenant),
            (SELECT position FROM {s}.audit_forgotten AS forgotten WHERE forgotten.tenant = new.tenant), 0)
    ) THEN
        RAISE EXCEPTION 'audit_link: not the next places of a chain';
    END IF;
    INSERT INTO {s}.audit_chain (tenant, position, entry, chained, hash)
        SELECT * FROM unnest(tenants, positions, entries, times, hashes);
    DELETE FROM {s}.audit_waiting WHERE id = ANY (entries);
END $f$;
REVOKE EXECUTE ON FUNCTION {s}.audit_link(text[], bigint[], bigint[], timestamptz[], bytea[]) FROM PUBLIC;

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
-- Deletes the entries of a tenant up to a position, if all of them are too old, and says how many. What the application
-- gives with it says that who has the key wanted this, and is of no use for any other position.
CREATE FUNCTION {s}.audit_forget(whose text, until bigint, forgotten_at timestamptz, mac bytea) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp
SET enable_seqscan = off SET enable_hashjoin = off SET enable_mergejoin = off AS $f$
DECLARE
    old timestamptz := clock_timestamp() - make_interval(secs => {keep});
    gone bigint;
BEGIN
    -- As `Audit::start`, which adds to the chain.
    PERFORM pg_advisory_xact_lock({lock});
    IF EXISTS (
        SELECT FROM {s}.audit_chain AS chain LEFT JOIN {s}.audit_log AS log ON log.id = chain.entry
        WHERE chain.tenant = whose AND position <= until AND (chained < old AND at < old) IS NOT TRUE
    ) THEN
        RAISE EXCEPTION 'audit_forget: some of these entries are younger than {keep} seconds, for which `AuditTables::keep` keeps them';
    END IF;
    INSERT INTO {s}.audit_forgotten SELECT tenant, position, hash, forgotten_at, audit_forget.mac FROM {s}.audit_chain
        WHERE tenant = whose AND position = until
        ON CONFLICT (tenant) DO UPDATE SET position = excluded.position, hash = excluded.hash, at = excluded.at, mac = excluded.mac;
    IF NOT FOUND THEN
        RETURN 0;
    END IF;
    PERFORM set_config('ironwire.audit_forgets', 'yes', true);
    DELETE FROM {s}.audit_log WHERE id IN
        (SELECT entry FROM {s}.audit_chain WHERE tenant = whose AND position <= until);
    DELETE FROM {s}.audit_chain WHERE tenant = whose AND position <= until;
    GET DIAGNOSTICS gone = ROW_COUNT;
    PERFORM set_config('ironwire.audit_forgets', '', true);
    RETURN gone;
END $f$;
REVOKE EXECUTE ON FUNCTION {s}.audit_forget(text, bigint, timestamptz, bytea) FROM PUBLIC;
"#;

const GRANTS: &str = r#"
GRANT USAGE ON SCHEMA {s} TO "{role}";
REVOKE ALL ON {s}.audit_log, {s}.audit_waiting, {s}.audit_chain, {s}.audit_forgotten FROM "{role}";
GRANT SELECT ON {s}.audit_log, {s}.audit_waiting, {s}.audit_chain, {s}.audit_forgotten TO "{role}";
-- Neither the number of an entry nor its time.
GRANT INSERT (tenant, issuer, actor, via, action, kind, item, request, changes) ON {s}.audit_log TO "{role}";
GRANT EXECUTE ON FUNCTION {s}.audit_link(text[], bigint[], bigint[], timestamptz[], bytea[]) TO "{role}";
"#;
