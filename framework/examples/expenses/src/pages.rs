//! What each route does, and the pages.

use crate::Desk;
use crate::money::{CURRENCIES, Currency, MOST_PARTS, Transfer};
use crate::store::{self, Entry, Expense, Group, Member};
use ironwire_data::DataError;
use ironwire_html::{Page, SeeOther, Template, askama};
use ironwire_security::AuthUser;
use ironwire_sse::{Event, EventStream};
use ironwire_web::{
    AppError, Form, FromRequest, HeaderValue, IntoResponse, InvalidField, Method, Path, Query, Request, Response,
    State, StatusCode, header,
};
use serde::Deserialize;
use std::collections::HashMap;
use time::macros::format_description;
use time::{Date, OffsetDateTime};

/// Who has signed in. A browser that asks for a page without that goes to the sign-in first, and then to its page.
pub struct Person {
    id: i64,
    name: String,
    user: AuthUser,
}

impl FromRequest<Desk> for Person {
    type Rejection = Response;

    async fn from_request(request: &mut Request, desk: &Desk) -> Result<Person, Response> {
        let user = match AuthUser::from_request(request, desk).await {
            Ok(user) => user,
            Err(error) if error.status() == StatusCode::UNAUTHORIZED && request.method() == Method::GET => {
                // Only the paths of this application come here. None has a character that a query would need encoded.
                let login = SeeOther::to(&format!("/login?return_to={}", request.uri().path()));
                return Err(login.into_response());
            }
            Err(error) => return Err(error.into_response()),
        };
        Person::known(desk, user).await.map_err(IntoResponse::into_response)
    }
}

impl Person {
    async fn known(desk: &Desk, user: AuthUser) -> Result<Person, AppError> {
        let name = display_name(&user);
        let (id, name) = store::person(&desk.db, user.issuer(), user.subject(), name.as_deref()).await?;
        Ok(Person { id, name, user })
    }
}

/// What the others see. Never the e-mail address, which somebody may not want to show.
fn display_name(user: &AuthUser) -> Option<String> {
    let claim = |it: &str| user.claim::<String>(it).map(|it| one_line(&it, 60)).filter(|it| !it.is_empty());
    claim("name").or_else(|| claim("given_name"))
}

fn one_line(text: &str, most: usize) -> String {
    let words: Vec<&str> =
        text.split(|it: char| it.is_whitespace() || it.is_control()).filter(|it| !it.is_empty()).collect();
    words.join(" ").chars().take(most).collect()
}

fn wrong(field: &'static str, message: &'static str) -> InvalidField {
    InvalidField { field: field.into(), message: message.into() }
}

#[derive(Template)]
#[template(askama = askama, path = "error.html")]
struct ErrorPage {
    title: String,
    detail: String,
}

pub fn error(error: &AppError) -> impl IntoResponse + use<> {
    let title = error.status().canonical_reason().unwrap_or("Error").to_string();
    (error.status(), Page(ErrorPage { title, detail: error.detail().unwrap_or_default().to_string() }))
}

/// The framework has nothing for files of the application, so each is a route.
pub async fn style() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, HeaderValue::from_static("text/css; charset=utf-8"))], include_str!("../assets/app.css"))
}

pub async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"))],
        include_str!("../assets/app.js"),
    )
}

#[derive(Template)]
#[template(askama = askama, path = "welcome.html")]
struct Welcome;

#[derive(Template)]
#[template(askama = askama, path = "home.html")]
struct Home {
    person: String,
    groups: Vec<(Group, i64)>,
    currencies: &'static [Currency],
    name: String,
    errors: Vec<InvalidField>,
}

async fn home_page(
    desk: &Desk,
    person: Person,
    name: String,
    errors: Vec<InvalidField>,
) -> Result<Page<Home>, AppError> {
    let groups = store::groups_of(&desk.db, person.id).await?;
    Ok(Page(Home { person: person.name, groups, currencies: &CURRENCIES, name, errors }))
}

pub async fn home(user: Result<AuthUser, AppError>, State(desk): State<Desk>) -> Result<Response, AppError> {
    let user = match user {
        Ok(user) => user,
        Err(error) if error.status() == StatusCode::UNAUTHORIZED => return Ok(Page(Welcome).into_response()),
        Err(error) => return Err(error),
    };
    let person = Person::known(&desk, user).await?;
    Ok(home_page(&desk, person, String::new(), Vec::new()).await?.into_response())
}

#[derive(Deserialize)]
pub struct NewGroup {
    #[serde(default)]
    name: String,
    currency: String,
}

pub async fn create_group(
    person: Person,
    State(desk): State<Desk>,
    Form(it): Form<NewGroup>,
) -> Result<Response, AppError> {
    let name = one_line(&it.name, 80);
    let currency = Currency::find(&it.currency).ok_or_else(|| AppError::bad_request("There is no such currency."))?;
    if name.is_empty() {
        let page = home_page(&desk, person, name, vec![wrong("name", "Give the group a name.")]).await?;
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
    }
    let id = store::create_group(&desk.db, &name, currency, person.id).await?;
    Ok(SeeOther::to(&format!("/groups/{id}"))?.into_response())
}

struct Owed {
    transfer: Transfer,
    from: String,
    to: String,
    /// Whether it is about who looks at the page.
    is_mine: bool,
}

#[derive(Template)]
#[template(askama = askama, path = "group.html")]
struct GroupPage {
    group: Group,
    me: i64,
    members: Vec<Member>,
    owed: Vec<Owed>,
    entries: Vec<Entry>,
    invitation: Option<String>,
    url: std::sync::Arc<str>,
    from: String,
}

pub async fn group(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, AppError> {
    // Before anything is read, so that no change gets lost between the two.
    let from = desk.feed.position();
    let group = store::find_group(&desk.db, id, person.id).await?;
    let invitation = store::invitation(&desk.db, id).await?;
    // One view of both, so that the list fits the balances.
    let mut read = desk.db.pool().begin().await.map_err(DataError::from)?;
    let one_view = ironwire_data::sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY");
    one_view.execute(&mut *read).await.map_err(DataError::from)?;
    let members = store::members(&mut read, id).await?;
    let entries = store::entries(&mut read, id).await?;
    drop(read);
    let name = |id: i64| members.iter().find(|it| it.id == id).map(|it| it.name.clone()).unwrap_or_default();
    let owed = store::transfers(&members).into_iter().map(|it| Owed {
        transfer: it,
        from: name(it.from),
        to: name(it.to),
        is_mine: it.from == person.id || it.to == person.id,
    });
    let owed = owed.collect();
    Ok(Page(GroupPage { group, me: person.id, owed, members, entries, invitation, url: desk.url, from }))
}

#[derive(Deserialize)]
pub struct From {
    from: Option<String>,
}

/// Says that something has changed, and not what: the page then asks for itself again, with the rights of its user.
pub async fn events(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
    Query(it): Query<From>,
    events: EventStream,
) -> Result<Response, AppError> {
    store::find_group(&desk.db, id, person.id).await?;
    events.after(it.from).until(person.user.expires()).at_most(200).follow(&desk.feed, &format!("group:{id}"))
}

/// After a commit. The change stays if this fails: then the others see it when they load the page.
async fn tell(desk: &Desk, group: i64) {
    let sent = match Event::json("changed", &()) {
        Ok(event) => desk.feed.send(&format!("group:{group}"), event).await.map_err(|it| it.to_string()),
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = sent {
        tracing::warn!(group, error, "open pages do not hear of a change");
    }
}

pub async fn renew_invitation(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
) -> Result<SeeOther, AppError> {
    store::renew_invitation(&desk.db, id, person.id).await?;
    tell(&desk, id).await;
    SeeOther::to(&format!("/groups/{id}"))
}

#[derive(Template)]
#[template(askama = askama, path = "join.html")]
struct Join {
    group: Group,
    invitation: String,
}

pub async fn invited(
    _: Person,
    State(desk): State<Desk>,
    Path(invitation): Path<String>,
) -> Result<impl IntoResponse, AppError> {
    Ok(Page(Join { group: store::invited_to(&desk.db, &invitation).await?, invitation }))
}

pub async fn join(
    person: Person,
    State(desk): State<Desk>,
    Path(invitation): Path<String>,
) -> Result<SeeOther, AppError> {
    let id = store::join(&desk.db, &invitation, person.id).await?;
    tell(&desk, id).await;
    SeeOther::to(&format!("/groups/{id}"))
}

/// A person in the form of an expense.
struct Row {
    id: i64,
    name: String,
    parts: String,
    has_paid: bool,
}

#[derive(Template)]
#[template(askama = askama, path = "expense.html")]
struct ExpensePage {
    group: Group,
    rows: Vec<Row>,
    title: String,
    amount: String,
    paid_on: String,
    form: String,
    errors: Vec<InvalidField>,
}

async fn members_of(desk: &Desk, group: i64) -> Result<Vec<Member>, AppError> {
    let mut read = desk.db.pool().acquire().await.map_err(DataError::from)?;
    store::members(&mut read, group).await
}

pub async fn new_expense(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
) -> Result<impl IntoResponse, AppError> {
    let group = store::find_group(&desk.db, id, person.id).await?;
    let members = members_of(&desk, id).await?.into_iter();
    let rows = members.map(|it| Row { has_paid: it.id == person.id, id: it.id, name: it.name, parts: "1".into() });
    Ok(Page(ExpensePage {
        group,
        rows: rows.collect(),
        title: String::new(),
        amount: String::new(),
        paid_on: OffsetDateTime::now_utc().date().to_string(),
        form: store::new_form(&desk.db).await?,
        errors: Vec::new(),
    }))
}

/// The form has one field for each person, `parts_7`, so it is a map and not a struct.
pub async fn add_expense(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
    Form(fields): Form<HashMap<String, String>>,
) -> Result<Response, AppError> {
    let group = store::find_group(&desk.db, id, person.id).await?;
    let members = members_of(&desk, id).await?;
    let field = |name: &str| fields.get(name).map(String::as_str).unwrap_or_default();
    let mut errors = Vec::new();
    let title = one_line(field("title"), 120);
    if title.is_empty() {
        errors.push(wrong("title", "Say what it was for."));
    }
    let amount = group.currency.read(field("amount")).unwrap_or_else(|| {
        errors.push(wrong("amount", "Write an amount such as 12.50."));
        0
    });
    let paid_on = Date::parse(field("paid_on"), format_description!("[year]-[month]-[day]")).ok();
    // The day can have begun somewhere already where it has not here.
    let tomorrow = OffsetDateTime::now_utc().date().next_day().unwrap_or(Date::MAX);
    let paid_on = paid_on.filter(|it| it.year() >= 2000 && *it <= tomorrow).unwrap_or_else(|| {
        errors.push(wrong("paid_on", "Choose a day that is not in the future."));
        tomorrow
    });
    let paid_by =
        field("paid_by").parse().ok().filter(|id| members.iter().any(|it| it.id == *id)).unwrap_or_else(|| {
            errors.push(wrong("paid_by", "Choose who paid."));
            0
        });
    let typed: Vec<(i64, &str)> = members.iter().map(|it| (it.id, field(&format!("parts_{}", it.id)).trim())).collect();
    let read = |text: &str| if text.is_empty() { Some(0) } else { text.parse().ok().filter(|it| *it <= MOST_PARTS) };
    let parts: Option<Vec<(i64, u32)>> = typed.iter().map(|(id, text)| Some((*id, read(text)?))).collect();
    let parts = parts.filter(|it| it.iter().any(|it| it.1 > 0)).unwrap_or_else(|| {
        errors.push(wrong("parts", "Give somebody a part, with whole numbers up to 100."));
        Vec::new()
    });
    let form = field("form").to_string();
    if form.is_empty() || form.len() > 40 {
        return Err(AppError::bad_request("The form is not complete. Open it again."));
    }
    if !errors.is_empty() {
        let rows = members.iter().zip(&typed).map(|(it, typed)| Row {
            id: it.id,
            name: it.name.clone(),
            parts: typed.1.to_string(),
            has_paid: it.id == paid_by,
        });
        let rows = rows.collect();
        let (amount, paid_on) = (field("amount").to_string(), field("paid_on").to_string());
        let page = Page(ExpensePage { group, rows, title, amount, paid_on, form, errors });
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
    }
    let expense = Expense { title, amount, paid_by, paid_on, parts, form };
    store::add_expense(&desk.db, id, person.id, &expense).await?;
    tell(&desk, id).await;
    Ok(SeeOther::to(&format!("/groups/{id}"))?.into_response())
}

#[derive(Deserialize)]
pub struct Payment {
    from: i64,
    to: i64,
    amount: i64,
}

pub async fn add_payment(
    person: Person,
    State(desk): State<Desk>,
    Path(id): Path<i64>,
    Form(it): Form<Payment>,
) -> Result<SeeOther, AppError> {
    // First, so that a stranger does not hear anything else.
    store::find_group(&desk.db, id, person.id).await?;
    let transfer = Transfer { from: it.from, to: it.to, amount: it.amount };
    store::add_payment(&desk.db, id, person.id, transfer).await?;
    tell(&desk, id).await;
    SeeOther::to(&format!("/groups/{id}"))
}

pub async fn delete_entry(
    person: Person,
    State(desk): State<Desk>,
    Path((id, entry)): Path<(i64, i64)>,
) -> Result<SeeOther, AppError> {
    store::delete_entry(&desk.db, id, person.id, entry).await?;
    tell(&desk, id).await;
    SeeOther::to(&format!("/groups/{id}"))
}
