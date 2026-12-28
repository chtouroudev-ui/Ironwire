//! What the program is made of.

use crate::List;
use crate::guard::Guard;
use crate::page;
use crate::watch::Instance;
use ironwire_web::settings::invalid;
use ironwire_web::{App, Router, get};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;

/// A password shorter than this could be guessed.
const SHORTEST: usize = 16;

/// An application and its instances.
pub(crate) struct Application {
    pub name: String,
    pub dashboard: Option<String>,
    pub instances: Vec<Instance>,
}

/// All applications of a list. A clone shows the same.
#[derive(Clone)]
pub struct Board(pub(crate) Arc<Vec<Application>>);

impl std::fmt::Debug for Board {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter().map(|it| &it.name)).finish()
    }
}

/// Asks the applications, until it is dropped.
#[must_use = "it stops when this is dropped"]
#[derive(Debug)]
pub struct Watching(#[allow(dead_code)] JoinSet<()>);

impl Board {
    pub fn new(list: List) -> io::Result<Board> {
        let all = list.all.into_iter().map(|it| {
            let instances = it.addresses.into_iter().map(|address| Instance::new(address, it.token.clone()));
            Ok(Application { name: it.name, dashboard: it.dashboard, instances: instances.collect::<io::Result<_>>()? })
        });
        Ok(Board(Arc::new(all.collect::<io::Result<_>>()?)))
    }

    /// Asks each instance now, and then again after this time, from the end of one answer. Each is asked by itself, so a slow one
    /// does not hold up the others.
    pub fn watch(&self, every: Duration) -> Watching {
        let mut all = JoinSet::new();
        for (at, application) in self.0.iter().enumerate() {
            for which in 0..application.instances.len() {
                let board = self.0.clone();
                all.spawn(async move {
                    let mut turns = tokio::time::interval(every);
                    turns.set_missed_tick_behavior(MissedTickBehavior::Delay);
                    loop {
                        turns.tick().await;
                        board[at].instances[which].ask(&board[at].name).await;
                    }
                });
            }
        }
        Watching(all)
    }

    /// The page, at `/`. With a password, each request needs it (HTTP Basic, with any name). Without one, only names and addresses
    /// of this machine are right in `Host`: listen on 127.0.0.1 then.
    pub fn app(&self, password: Option<&str>) -> io::Result<App> {
        if password.is_some_and(|it| it.len() < SHORTEST) {
            return Err(invalid(format!("the password of the board needs at least {SHORTEST} characters")));
        }
        let router = Router::new().route("/", get(page::page)).route("/board.css", get(page::style));
        Ok(router.layer(Guard(password.map(Into::into))).with_state(self.clone()))
    }
}
