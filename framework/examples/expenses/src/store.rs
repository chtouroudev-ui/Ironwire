//! The tables, and all SQL. Whoever is not in a group gets the same 404 as for a group that does not exist.

use crate::money::{self, Currency, Transfer};
use ironwire_data::sqlx::{self, PgConnection};
use ironwire_data::{DataError, Database};
use ironwire_web::AppError;
use sea_orm_migration::prelude::*;
use time::Date;

/// How many people a group can have.
pub const MOST_MEMBERS: i64 = 50;
/// How many groups one person can be in.
pub const MOST_GROUPS: i64 = 100;
/// How many expenses and payments the page of a group shows. The balances count all.
const SHOWN: i64 = 200;

pub struct Tables;

impl MigrationName for Tables {
    fn name(&self) -> &str {
        "expenses_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Tables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // The group is in each key, so nobody outside it can be in one of its rows.
        let sql = "CREATE TABLE people (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            issuer text NOT NULL,
            subject text NOT NULL,
            name text NOT NULL,
            UNIQUE (issuer, subject)
        );
        CREATE TABLE groups (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            name text NOT NULL,
            currency text NOT NULL,
            invitation text NOT NULL UNIQUE DEFAULT gen_random_uuid()::text,
            invitation_ends timestamptz NOT NULL DEFAULT now() + interval '7 days'
        );
        CREATE TABLE members (
            group_id bigint NOT NULL REFERENCES groups,
            person bigint NOT NULL REFERENCES people,
            PRIMARY KEY (group_id, person)
        );
        CREATE INDEX members_person ON members (person);
        -- Something that was paid: an expense for several people, or a payment from one to another, which
        -- has one share, of the one who got it.
        CREATE TABLE entries (
            id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            group_id bigint NOT NULL,
            is_payment boolean NOT NULL,
            title text NOT NULL,
            amount bigint NOT NULL CHECK (amount > 0),
            paid_by bigint NOT NULL,
            paid_on date NOT NULL,
            written_by bigint NOT NULL,
            deleted_by bigint,
            -- Of the form that it came from, so that one that is sent twice counts once.
            form text NOT NULL,
            UNIQUE (group_id, form),
            UNIQUE (group_id, id),
            FOREIGN KEY (group_id, paid_by) REFERENCES members,
            FOREIGN KEY (group_id, written_by) REFERENCES members,
            FOREIGN KEY (group_id, deleted_by) REFERENCES members
        );
        CREATE TABLE shares (
            group_id bigint NOT NULL,
            entry bigint NOT NULL,
            person bigint NOT NULL,
            amount bigint NOT NULL CHECK (amount >= 0),
            PRIMARY KEY (group_id, entry, person),
            FOREIGN KEY (group_id, entry) REFERENCES entries (group_id, id),
            FOREIGN KEY (group_id, person) REFERENCES members
        )";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

/// The number and the name of somebody who has signed in. `name` is what their provider says now; if it says
/// nothing, they keep the one that they had.
pub async fn person(db: &Database, issuer: &str, subject: &str, name: Option<&str>) -> Result<(i64, String), AppError> {
    let sql = "SELECT id, name FROM people WHERE issuer = $1 AND subject = $2 AND name = coalesce($3, name)";
    let find = sqlx::query_as::<_, (i64, String)>(sql).bind(issuer).bind(subject).bind(name);
    if let Some(found) = find.fetch_optional(db).await.map_err(DataError::from)? {
        return Ok(found);
    }
    let sql = "INSERT INTO people AS p (issuer, subject, name) VALUES ($1, $2, coalesce($3, 'Somebody'))
        ON CONFLICT (issuer, subject) DO UPDATE SET name = coalesce($3, p.name) RETURNING id, name";
    let insert = sqlx::query_as(sql).bind(issuer).bind(subject).bind(name);
    Ok(insert.fetch_one(db).await.map_err(DataError::from)?)
}

pub struct Group {
    pub id: i64,
    pub name: String,
    pub currency: &'static Currency,
}

fn group((id, name, currency): (i64, String, String)) -> Result<Group, AppError> {
    let currency = Currency::find(&currency).ok_or_else(|| AppError::internal("a group has an unknown currency"))?;
    Ok(Group { id, name, currency })
}

/// 404 unless `person` is in it.
pub async fn find_group(db: &Database, id: i64, person: i64) -> Result<Group, AppError> {
    let sql = "SELECT id, name, currency FROM groups JOIN members ON group_id = id WHERE id = $1 AND person = $2";
    let row = sqlx::query_as(sql).bind(id).bind(person).fetch_optional(db).await.map_err(DataError::from)?;
    group(row.ok_or_else(AppError::not_found)?)
}

/// The same for a change: until it is over, no other change of this group begins.
async fn lock_group(change: &mut PgConnection, id: i64, person: i64) -> Result<(), AppError> {
    let sql = "SELECT 1 FROM groups JOIN members ON group_id = id WHERE id = $1 AND person = $2 FOR UPDATE OF groups";
    let row = sqlx::query(sql).bind(id).bind(person).fetch_optional(change).await.map_err(DataError::from)?;
    row.map(drop).ok_or_else(AppError::not_found)
}

/// The groups of somebody, with what they are owed in each.
pub async fn groups_of(db: &Database, person: i64) -> Result<Vec<(Group, i64)>, AppError> {
    let sql = "SELECT id, name, currency, (
            coalesce((SELECT sum(amount) FROM entries e
                WHERE e.group_id = g.id AND paid_by = $1 AND deleted_by IS NULL), 0)
            - coalesce((SELECT sum(s.amount) FROM shares s JOIN entries e ON e.group_id = s.group_id AND e.id = entry
                WHERE s.group_id = g.id AND person = $1 AND deleted_by IS NULL), 0)
        )::bigint
        FROM groups g JOIN members m ON m.group_id = g.id WHERE m.person = $1 ORDER BY id DESC";
    let rows = sqlx::query_as::<_, (i64, String, String, i64)>(sql).bind(person);
    let rows = rows.fetch_all(db).await.map_err(DataError::from)?;
    rows.into_iter().map(|(id, name, currency, owed)| Ok((group((id, name, currency))?, owed))).collect()
}

async fn has_room(change: &mut PgConnection, person: i64) -> Result<(), AppError> {
    // The lock is on the person: who joins two groups at once waits.
    let lock = sqlx::query("SELECT 1 FROM people WHERE id = $1 FOR UPDATE").bind(person);
    lock.execute(&mut *change).await.map_err(DataError::from)?;
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM members WHERE person = $1").bind(person);
    if count.fetch_one(change).await.map_err(DataError::from)? >= MOST_GROUPS {
        return Err(AppError::conflict("You are in too many groups already."));
    }
    Ok(())
}

async fn add_member(change: &mut PgConnection, group: i64, person: i64) -> Result<(), AppError> {
    let insert = sqlx::query("INSERT INTO members VALUES ($1, $2)").bind(group).bind(person);
    insert.execute(change).await.map_err(DataError::from)?;
    Ok(())
}

pub async fn create_group(db: &Database, name: &str, currency: &Currency, person: i64) -> Result<i64, AppError> {
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    has_room(&mut change, person).await?;
    let insert = sqlx::query_scalar("INSERT INTO groups (name, currency) VALUES ($1, $2) RETURNING id");
    let insert = insert.bind(name).bind(currency.code).fetch_one(&mut *change).await;
    let id: i64 = insert.map_err(DataError::from)?;
    add_member(&mut change, id, person).await?;
    change.commit().await.map_err(DataError::from)?;
    Ok(id)
}

/// The invitation of a group, unless it has ended.
pub async fn invitation(db: &Database, group: i64) -> Result<Option<String>, AppError> {
    let sql = "SELECT invitation FROM groups WHERE id = $1 AND invitation_ends > now()";
    Ok(sqlx::query_scalar(sql).bind(group).fetch_optional(db).await.map_err(DataError::from)?)
}

/// Makes another one. The one before it stops at once.
pub async fn renew_invitation(db: &Database, group: i64, person: i64) -> Result<(), AppError> {
    let sql = "UPDATE groups SET invitation = DEFAULT, invitation_ends = DEFAULT
        WHERE id = $1 AND EXISTS (SELECT 1 FROM members WHERE group_id = $1 AND person = $2)";
    let done = sqlx::query(sql).bind(group).bind(person).execute(db).await.map_err(DataError::from)?;
    if done.rows_affected() == 0 { Err(AppError::not_found()) } else { Ok(()) }
}

/// The group that an invitation is for.
pub async fn invited_to(db: &Database, invitation: &str) -> Result<Group, AppError> {
    let sql = "SELECT id, name, currency FROM groups WHERE invitation = $1 AND invitation_ends > now()";
    let row = sqlx::query_as(sql).bind(invitation).fetch_optional(db).await.map_err(DataError::from)?;
    group(row.ok_or_else(|| AppError::not_found().with_detail("This invitation has ended. Ask for a new one."))?)
}

/// Joins the group of an invitation. Nothing happens to who is in it already.
pub async fn join(db: &Database, invitation: &str, person: i64) -> Result<i64, AppError> {
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    // The person first and then the group, as everywhere, so that two changes never wait for each other.
    let room = has_room(&mut change, person).await;
    let sql = "SELECT id FROM groups WHERE invitation = $1 AND invitation_ends > now() FOR UPDATE";
    let group = sqlx::query_scalar::<_, i64>(sql).bind(invitation).fetch_optional(&mut *change).await;
    let group = group.map_err(DataError::from)?.ok_or_else(AppError::not_found)?;
    let sql = "SELECT count(*), count(*) FILTER (WHERE person = $2) FROM members WHERE group_id = $1";
    let count = sqlx::query_as::<_, (i64, i64)>(sql).bind(group).bind(person).fetch_one(&mut *change).await;
    let (count, is_member) = count.map_err(DataError::from)?;
    if is_member == 0 {
        room?;
        if count >= MOST_MEMBERS {
            return Err(AppError::conflict("This group is full."));
        }
        add_member(&mut change, group, person).await?;
        change.commit().await.map_err(DataError::from)?;
    }
    Ok(group)
}

pub struct Member {
    pub id: i64,
    pub name: String,
    /// What they are owed, or owe if it is below zero.
    pub balance: i64,
}

/// All of a group, in the order in which they first signed in.
pub async fn members(db: &mut PgConnection, group: i64) -> Result<Vec<Member>, AppError> {
    let sql = "SELECT p.id, p.name, (coalesce(paid.sum, 0) - coalesce(used.sum, 0))::bigint
        FROM members m JOIN people p ON p.id = m.person
        LEFT JOIN (SELECT paid_by, sum(amount) FROM entries WHERE group_id = $1 AND deleted_by IS NULL
            GROUP BY paid_by) paid ON paid.paid_by = p.id
        LEFT JOIN (SELECT person, sum(s.amount) FROM shares s JOIN entries e ON e.group_id = s.group_id AND e.id = entry
            WHERE s.group_id = $1 AND deleted_by IS NULL GROUP BY person) used ON used.person = p.id
        WHERE m.group_id = $1 ORDER BY p.id";
    let rows = sqlx::query_as::<_, (i64, String, i64)>(sql).bind(group).fetch_all(db).await.map_err(DataError::from)?;
    Ok(rows.into_iter().map(|(id, name, balance)| Member { id, name, balance }).collect())
}

pub fn transfers(members: &[Member]) -> Vec<Transfer> {
    money::settle(&members.iter().map(|it| (it.id, it.balance)).collect::<Vec<_>>())
}

pub struct Entry {
    pub id: i64,
    pub is_payment: bool,
    pub title: String,
    pub amount: i64,
    pub paid_by: String,
    pub paid_on: Date,
    pub deleted_by: Option<String>,
    /// Who it was for, with a comma between two.
    pub shared_by: String,
}

/// The newest entries, also those that were deleted.
pub async fn entries(db: &mut PgConnection, group: i64) -> Result<Vec<Entry>, AppError> {
    let sql = "SELECT e.id, is_payment, title, amount, payer.name, paid_on, deleter.name,
            (SELECT string_agg(p.name, ', ' ORDER BY p.id) FROM shares s JOIN people p ON p.id = s.person
                WHERE s.group_id = $1 AND s.entry = e.id)
        FROM entries e JOIN people payer ON payer.id = paid_by LEFT JOIN people deleter ON deleter.id = deleted_by
        WHERE group_id = $1 ORDER BY paid_on DESC, e.id DESC LIMIT $2";
    type Row = (i64, bool, String, i64, String, Date, Option<String>, String);
    let rows = sqlx::query_as::<_, Row>(sql).bind(group).bind(SHOWN).fetch_all(db).await.map_err(DataError::from)?;
    let entry = |(id, is_payment, title, amount, paid_by, paid_on, deleted_by, shared_by)| Entry {
        id,
        is_payment,
        title,
        amount,
        paid_by,
        paid_on,
        deleted_by,
        shared_by,
    };
    Ok(rows.into_iter().map(entry).collect())
}

/// An expense that somebody has filled in.
pub struct Expense {
    pub title: String,
    pub amount: i64,
    pub paid_by: i64,
    pub paid_on: Date,
    /// How many parts each one has.
    pub parts: Vec<(i64, u32)>,
    pub form: String,
}

/// Writes it down with the share of each. Nothing happens if the same form was there already.
pub async fn add_expense(db: &Database, group: i64, person: i64, it: &Expense) -> Result<(), AppError> {
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    lock_group(&mut change, group, person).await?;
    let count = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM entries WHERE group_id = $1").bind(group);
    let turn = count.fetch_one(&mut *change).await.map_err(DataError::from)? as usize;
    let parts: Vec<u32> = it.parts.iter().map(|it| it.1).collect();
    let shares = money::split(it.amount, &parts, turn);
    let shares: Vec<(i64, i64)> =
        it.parts.iter().zip(shares).filter(|it| it.0.1 > 0).map(|it| (it.0.0, it.1)).collect();
    if shares.is_empty() {
        return Err(AppError::bad_request("Nobody shares this expense."));
    }
    let entry = New { group, person, is_payment: false, title: &it.title, amount: it.amount, paid_by: it.paid_by };
    entry.write(&mut change, Some(it.paid_on), &it.form, &shares).await?;
    change.commit().await.map_err(DataError::from)?;
    Ok(())
}

/// Writes down that one has paid another what they owed. Only the two can say so, and only while exactly this
/// is still owed: two who press the button at the same time are one payment.
pub async fn add_payment(db: &Database, group: i64, person: i64, it: Transfer) -> Result<(), AppError> {
    if person != it.from && person != it.to {
        return Err(AppError::new(ironwire_web::StatusCode::FORBIDDEN).with_detail("Only the two can say so."));
    }
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    lock_group(&mut change, group, person).await?;
    if !transfers(&members(&mut change, group).await?).contains(&it) {
        return Err(AppError::conflict("The balances have changed since. Look at the group again."));
    }
    let entry = New { group, person, is_payment: true, title: "Payment", amount: it.amount, paid_by: it.from };
    let form = sqlx::query_scalar::<_, String>("SELECT gen_random_uuid()::text").fetch_one(&mut *change).await;
    entry.write(&mut change, None, &form.map_err(DataError::from)?, &[(it.to, it.amount)]).await?;
    change.commit().await.map_err(DataError::from)?;
    Ok(())
}

struct New<'a> {
    group: i64,
    person: i64,
    is_payment: bool,
    title: &'a str,
    amount: i64,
    paid_by: i64,
}

impl New<'_> {
    async fn write(
        &self,
        change: &mut PgConnection,
        paid_on: Option<Date>,
        form: &str,
        shares: &[(i64, i64)],
    ) -> Result<(), AppError> {
        let sql = "INSERT INTO entries (group_id, written_by, is_payment, title, amount, paid_by, paid_on, form)
            VALUES ($1, $2, $3, $4, $5, $6, coalesce($7, current_date), $8)
            ON CONFLICT (group_id, form) DO NOTHING RETURNING id";
        let insert = sqlx::query_scalar::<_, i64>(sql).bind(self.group).bind(self.person).bind(self.is_payment);
        let insert = insert.bind(self.title).bind(self.amount).bind(self.paid_by).bind(paid_on).bind(form);
        let Some(entry) = insert.fetch_optional(&mut *change).await.map_err(DataError::from)? else { return Ok(()) };
        for (person, amount) in shares {
            let insert = sqlx::query("INSERT INTO shares VALUES ($1, $2, $3, $4)").bind(self.group).bind(entry);
            insert.bind(person).bind(amount).execute(&mut *change).await.map_err(DataError::from)?;
        }
        Ok(())
    }
}

/// It counts no more, and stays on the page with the name of who deleted it.
pub async fn delete_entry(db: &Database, group: i64, person: i64, entry: i64) -> Result<(), AppError> {
    let mut change = db.pool().begin().await.map_err(DataError::from)?;
    lock_group(&mut change, group, person).await?;
    let sql = "UPDATE entries SET deleted_by = coalesce(deleted_by, $3) WHERE group_id = $1 AND id = $2";
    let update = sqlx::query(sql).bind(group).bind(entry).bind(person).execute(&mut *change).await;
    if update.map_err(DataError::from)?.rows_affected() == 0 {
        return Err(AppError::not_found());
    }
    change.commit().await.map_err(DataError::from)?;
    Ok(())
}

/// A name for a form, so that it counts once.
pub async fn new_form(db: &Database) -> Result<String, AppError> {
    let form = sqlx::query_scalar("SELECT gen_random_uuid()::text").fetch_one(db).await;
    Ok(form.map_err(DataError::from)?)
}
