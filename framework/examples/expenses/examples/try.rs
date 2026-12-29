//! The application on this machine without an identity provider: http://localhost:8080/try has a button for each of
//! three people, who are signed in without any proof. **Never where somebody else can reach it**: it only
//! listens on 127.0.0.1.
//!
//! Needs DATABASE_URL, a PostgreSQL that is there for nothing else. PORT is 8080 if it is not set.

use expenses::{Desk, Migrator, app};
use ironwire_data::{DataConfig, Database, sqlx};
use ironwire_html::SeeOther;
use ironwire_security::{Auth, AuthUser, MemoryStore, SessionConfig, Sessions};
use ironwire_web::{
    AppError, BoxError, Config, HeaderMap, HeaderValue, IntoResponse, Method, Path, Response, Router, Server,
    StatusCode, get, header, post,
};

const NAMES: [&str; 3] = ["Ada", "Bob", "Eve"];

fn sign_in(sessions: Sessions) -> Router<Desk> {
    let ended = sessions.clone();
    // The state is that of the application, which has no place for `Sessions`: so each closure has its own.
    let begin = move |method: Method, headers: HeaderMap, Path(name): Path<String>| {
        let sessions = sessions.clone();
        async move {
            let name = NAMES.into_iter().find(|it| *it == name).ok_or_else(AppError::not_found)?;
            // Its name on the pages is in the database already (`main`): only a provider can give a user claims.
            let user = AuthUser::new("try", name, Vec::new());
            Ok::<_, AppError>(see_home(sessions.begin(&method, &headers, user).await?))
        }
    };
    let end = move |method: Method, headers: HeaderMap| {
        let sessions = ended.clone();
        async move { Ok::<_, AppError>(see_home(sessions.finish(&method, &headers).await?)) }
    };
    let choose = async || {
        let buttons = NAMES.map(|it| format!("<form method=post action=/try/{it}><button>{it}</button></form>"));
        let kind = HeaderValue::from_static("text/html; charset=utf-8");
        ([(header::CONTENT_TYPE, kind)], format!("<!doctype html><title>Who are you?</title>{}", buttons.concat()))
    };
    Router::new()
        .route("/try", get(choose))
        .route("/login", get(async || SeeOther::to("/try")))
        .route("/try/:name", post(begin))
        .route("/logout", post(end))
}

fn see_home(cookie: HeaderValue) -> Response {
    let mut response = StatusCode::SEE_OTHER.into_response();
    response.headers_mut().insert(header::SET_COOKIE, cookie);
    response.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/"));
    response
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let mut config = Config::from_env()?;
    config.address.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    let url = format!("http://localhost:{}", config.address.port());
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;
    for name in NAMES {
        let sql = "INSERT INTO people (issuer, subject, name) VALUES ('try', $1, $1) ON CONFLICT DO NOTHING";
        sqlx::query(sql).bind(name).execute(&db).await?;
    }
    let sessions = Sessions::new(MemoryStore::default(), &SessionConfig::new(&url))?;
    let desk = Desk::new(db, Auth::new().with_sessions(sessions.clone()), &url);
    println!("{url}/try");
    Ok(Server::new(app(desk, sign_in(sessions)), config).run().await?)
}
