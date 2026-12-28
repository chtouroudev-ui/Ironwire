//! Row-level security of PostgreSQL: the database itself leaves out the rows of others.

use crate::Tenant;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, Statement};
use ironwire_data::sea_orm_migration::SchemaManager;
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::{AppError, BoxError};

/// The column that says whose a row is, for `CREATE TABLE`. An `INSERT` does not have to name it: it is the customer of the
/// transaction.
pub const TENANT_COLUMN: &str =
    "tenant text NOT NULL DEFAULT current_setting('ironwire.tenant', true) CHECK (tenant <> '')";

/// Sets the customer until the end of the transaction, and gives no row if there is another one.
const ENTER: &str = "SELECT set_config('ironwire.tenant', $1, true) \
    WHERE coalesce(current_setting('ironwire.tenant', true), '') IN ('', $1)";

/// Whether the role goes past the rules, and whether a customer is set before any was.
const ROLE: &str = "SELECT
    EXISTS (SELECT FROM pg_catalog.pg_roles WHERE (rolsuper OR rolbypassrls)
        AND (pg_catalog.pg_has_role(current_user, oid, 'MEMBER') OR pg_catalog.pg_has_role(session_user, oid, 'MEMBER'))),
    coalesce(pg_catalog.current_setting('ironwire.tenant', true), '') <> ''";

/// All that the role can read or write, except what belongs to PostgreSQL: its name, whether it is a table, and whether it
/// has the rule that `protect` makes, on a column that does not take `Acme` for `acme`.
const TABLES: &str = "SELECT n.nspname || '.' || c.relname, c.relkind IN ('r', 'p'),
    CASE WHEN c.relkind = 'v' THEN coalesce('security_invoker=true' = ANY (c.reloptions), false)
    ELSE c.relrowsecurity AND c.relforcerowsecurity AND EXISTS (SELECT FROM pg_catalog.pg_attribute a
        JOIN pg_catalog.pg_collation l ON l.oid = a.attcollation AND l.collisdeterministic
        WHERE a.attrelid = c.oid AND a.attname = 'tenant')
        AND EXISTS (SELECT FROM pg_catalog.pg_policy p
        WHERE p.polrelid = c.oid AND p.polname = 'ironwire_tenant' AND NOT p.polpermissive AND p.polcmd = '*'
        AND p.polroles = '{0}'
        AND pg_catalog.pg_get_expr(p.polqual, c.oid) = '(tenant = current_setting(''ironwire.tenant''::text, true))'
        AND pg_catalog.pg_get_expr(p.polwithcheck, c.oid) = '(tenant = current_setting(''ironwire.tenant''::text, true))')
    END
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
    WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f')
    AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
    AND pg_catalog.has_schema_privilege(n.oid, 'USAGE')
    AND (pg_catalog.has_table_privilege(c.oid, 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE')
        OR pg_catalog.has_any_column_privilege(c.oid, 'SELECT, INSERT, UPDATE'))
    ORDER BY 1";

/// Foreign keys by which one customer can reach the rows of another, since PostgreSQL does not ask the rules there: into a table
/// with the rule, from one without it or without the column `tenant` on both sides; and out of one, if a change of the shared
/// row changes those that point at it. PostgreSQL repeats that of a table for each partition, which says nothing new.
const REFERENCES: &str = "SELECT f.conrelid::regclass::text || ' (' || f.conname || ')' FROM pg_catalog.pg_constraint f
    LEFT JOIN pg_catalog.pg_policy a ON a.polrelid = f.conrelid AND a.polname = 'ironwire_tenant'
    LEFT JOIN pg_catalog.pg_policy b ON b.polrelid = f.confrelid AND b.polname = 'ironwire_tenant'
    WHERE f.contype = 'f' AND f.conparentid = 0 AND CASE
        WHEN b.oid IS NULL THEN a.oid IS NOT NULL AND (f.confdeltype NOT IN ('a', 'r') OR f.confupdtype NOT IN ('a', 'r'))
        ELSE a.oid IS NULL OR NOT EXISTS (
            SELECT FROM unnest(f.conkey, f.confkey) AS pair (here, there)
            JOIN pg_catalog.pg_attribute h ON h.attrelid = f.conrelid AND h.attnum = pair.here AND h.attname = 'tenant'
            JOIN pg_catalog.pg_attribute t ON t.attrelid = f.confrelid AND t.attnum = pair.there AND t.attname = 'tenant')
        END
    ORDER BY 1";

/// For a migration: from now on, a transaction sees, changes and adds only the rows of its customer in this table, and one
/// without a customer none. The table needs the column [`TENANT_COLUMN`].
///
/// ```no_run
/// use ironwire_data::sea_orm::{ConnectionTrait, DbErr};
/// use ironwire_data::sea_orm_migration::SchemaManager;
/// use ironwire_tenants::{TENANT_COLUMN, protect};
///
/// async fn up(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
///     let sql = format!("CREATE TABLE orders (id bigint GENERATED ALWAYS AS IDENTITY, item text NOT NULL,
///         {TENANT_COLUMN}, PRIMARY KEY (tenant, id))");
///     manager.get_connection().execute_unprepared(&sql).await?;
///     protect(manager, "orders").await
/// }
/// ```
///
/// It holds for the owner of the table too. The name is one of the program: lower-case letters, digits and `_`, with a
/// schema and a dot before it if there is one.
pub async fn protect(manager: &SchemaManager<'_>, table: &str) -> Result<(), DbErr> {
    let is_name =
        |it: &str| !it.is_empty() && it.bytes().all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'_');
    if table.split('.').count() > 2 || !table.split('.').all(is_name) {
        return Err(DbErr::Migration(format!("{table:?} is not the name of a table")));
    }
    let table = table.split('.').map(|it| format!("\"{it}\"")).collect::<Vec<_>>().join(".");
    // PostgreSQL shows a row if any permissive rule does and all restrictive ones do. So a rule that somebody adds later can
    // only take rows away.
    let rule = "tenant = current_setting('ironwire.tenant', true)";
    let sql = format!(
        "ALTER TABLE {table} ENABLE ROW LEVEL SECURITY;
        ALTER TABLE {table} FORCE ROW LEVEL SECURITY;
        CREATE POLICY ironwire_all ON {table} USING (true) WITH CHECK (true);
        CREATE POLICY ironwire_tenant ON {table} AS RESTRICTIVE USING ({rule}) WITH CHECK ({rule});"
    );
    manager.get_connection().execute_unprepared(&sql).await.map(drop)
}

/// A database whose transactions each belong to one customer. A clone is the same.
#[derive(Clone, Debug)]
pub struct TenantDatabase(Database);

impl TenantDatabase {
    /// Checks that nothing is left open, after the migrations and at each start. It is an error
    ///
    /// - if the role of the connection goes past the rules: a superuser, one with `BYPASSRLS`, or a member of one;
    /// - if it can read or write a table that [`protect`] was not called for, and that is not in `shared`. That goes for views
    ///   too, unless they have `security_invoker = true`, and for materialized views and foreign tables, which cannot have
    ///   rules;
    /// - if a foreign key reaches the rows of others, since PostgreSQL does not ask the rules there. One between two protected
    ///   tables needs the column `tenant` on both sides. One from a shared table to a protected one is refused, and so is one from
    ///   a protected table to a shared one that has `CASCADE`, `SET NULL` or `SET DEFAULT`: whoever deletes the shared row
    ///   would change the rows of all.
    ///
    /// `shared` has the names, such as `public.countries`, of what is for all customers, and of tables of the framework,
    /// such as `public.outbox`. In these, nothing is left out.
    pub async fn new(db: &Database, shared: &[&str]) -> Result<TenantDatabase, BoxError> {
        let (goes_past, is_set): (bool, bool) = sqlx::query_as(ROLE).fetch_one(db).await?;
        if goes_past {
            return Err("the role of the database is not bound by row-level security: it needs one that is no superuser and has no BYPASSRLS".into());
        }
        if is_set {
            return Err(
                "the settings of the connection or of the database name a customer for all: ironwire.tenant".into()
            );
        }
        let tables: Vec<(String, bool, bool)> = sqlx::query_as(TABLES).fetch_all(db).await?;
        let open = tables.into_iter().filter(|it| !it.2 && !shared.contains(&&*it.0));
        let open: Vec<String> =
            open.map(|(name, is_table, _)| if is_table { name } else { name + " (a view)" }).collect();
        if !open.is_empty() {
            return Err(format!(
                "each customer could see the rows of all in {}: call `protect` in a migration, or name it as shared",
                open.join(", ")
            )
            .into());
        }
        let references: Vec<String> = sqlx::query_scalar(REFERENCES).fetch_all(db).await?;
        if !references.is_empty() {
            let all = references.join(", ");
            return Err(format!("by these foreign keys, one customer can reach the rows of another: {all}. Between protected tables, they need the column tenant on both sides; from a shared table to a protected one there can be none; and to a shared one, no CASCADE, SET NULL or SET DEFAULT").into());
        }
        Ok(TenantDatabase(db.clone()))
    }

    /// Begins a transaction of this customer, for SeaORM and `Repository`. It sees no rows of others, whatever the statement
    /// asks for. It costs one round trip more than `Database::begin`.
    pub async fn begin(&self, tenant: &Tenant) -> Result<DatabaseTransaction, AppError> {
        let transaction = self.0.begin().await?;
        tenant.enter(&transaction).await?;
        Ok(transaction)
    }

    /// As `begin`, for SQLx.
    pub async fn begin_sqlx(&self, tenant: &Tenant) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, AppError> {
        let mut transaction = self.0.pool().begin().await.map_err(DataError::from)?;
        let set =
            sqlx::query(ENTER).bind(tenant.name()).fetch_optional(&mut *transaction).await.map_err(DataError::from)?;
        if set.is_none() { Err(another()) } else { Ok(transaction) }
    }

    /// The database without a customer: for shared tables, and for what needs a `Database`, such as `ironwire-jobs`. It sees
    /// no rows in the others.
    pub fn without_tenant(&self) -> &Database {
        &self.0
    }
}

fn another() -> AppError {
    AppError::internal("the transaction belongs to another customer")
}

impl Tenant {
    /// Makes a transaction that something else has begun, such as `ironwire-idempotency`, `ironwire-saga` or
    /// `ironwire-messaging`, one of this customer, until it ends. A 500 if it is already one of another.
    ///
    /// Only a database that [`TenantDatabase::new`] has checked keeps the customers apart.
    pub async fn enter(&self, transaction: &DatabaseTransaction) -> Result<(), AppError> {
        let set = Statement::from_sql_and_values(DbBackend::Postgres, ENTER, [self.name().into()]);
        let set = transaction.query_one_raw(set).await.map_err(DataError::from)?;
        if set.is_none() { Err(another()) } else { Ok(()) }
    }
}
