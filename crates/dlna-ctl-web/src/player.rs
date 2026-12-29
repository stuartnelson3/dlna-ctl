//! The one connection to the player, for all browsers.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use dlna_ctl_protocol::{Client, ConnectError, PROTOCOL, View};
use tokio::net::UnixStream;
use tokio::sync::watch;
use tokio::time::sleep;

use crate::events;

/// How long to wait before the next try. Each wait is twice as long as the
/// one before, up to a limit.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const LONGEST_WAIT: Duration = Duration::from_secs(10);

pub const LOST: &str = "The connection to the player broke.";
const NOBODY: &str = "The player does not run.";

/// What the browsers can know at one moment. It never changes.
#[derive(Debug)]
pub enum Player {
    /// And why, for a person to read.
    Away(String),
    Here(Box<Here>),
}

#[derive(Debug, Clone)]
pub struct Here {
    client: Client,
    view: View,
    /// The queue can be large, so all browsers share one text.
    queue: Bytes,
}

impl Here {
    fn new(client: Client, view: View) -> Self {
        let queue = events::event("queue", &*view.queue);
        Self {
            client,
            view,
            queue,
        }
    }

    fn with(&self, view: View) -> Self {
        if view.queue.revision != self.view.queue.revision {
            return Self::new(self.client.clone(), view);
        }
        Self {
            view,
            ..self.clone()
        }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    /// The event with the queue of [`Here::view`].
    pub fn queue(&self) -> &Bytes {
        &self.queue
    }

    pub fn media_server(&self) -> Ipv4Addr {
        self.client.hello().media_server
    }
}

/// Connects to the player, and tries again without end. This must run inside
/// a Tokio runtime.
pub fn follow(socket: PathBuf) -> watch::Receiver<Arc<Player>> {
    let (news, player) = watch::channel(Arc::new(Player::Away(NOBODY.to_string())));
    tokio::spawn(async move {
        let mut wait = FIRST_WAIT;
        loop {
            let reason = match connect(&socket).await {
                Ok(connection) => {
                    log::info!("connected to the player");
                    wait = FIRST_WAIT;
                    pass_on(connection, &news).await;
                    LOST.to_string()
                }
                Err(reason) => reason,
            };
            // Nobody has to hear the same reason again.
            let is_new = |old: &mut Arc<Player>| {
                let is_new = !matches!(&**old, Player::Away(old) if *old == reason);
                if is_new {
                    log::info!("{reason}");
                    *old = Arc::new(Player::Away(reason));
                }
                is_new
            };
            news.send_if_modified(is_new);
            tokio::select! {
                () = sleep(wait) => {}
                // No server is left.
                () = news.closed() => return,
            }
            wait = longer(wait);
        }
    });
    player
}

fn longer(wait: Duration) -> Duration {
    (wait * 2).min(LONGEST_WAIT)
}

type Connection = (Client, watch::Receiver<View>);

async fn connect(socket: &Path) -> Result<Connection, String> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|_| NOBODY.to_string())?;
    let client = Client::connect(stream, env!("CARGO_PKG_VERSION"))
        .await
        .map_err(|error| describe(&error))?;
    let views = client.watch().await.map_err(|_| LOST.to_string())?;
    Ok((client, views))
}

fn describe(error: &ConnectError) -> String {
    match error {
        ConnectError::NoHello => "The player does not answer, or it is too old.".to_string(),
        ConnectError::OtherProtocol { protocol, version } => {
            let (old, new) = if *protocol < PROTOCOL {
                ("player", "page")
            } else {
                ("page", "player")
            };
            format!("The {old} is older than the {new}. The player has the version {version}.")
        }
        ConnectError::Refused(reason) => format!("The player says: {reason}"),
        ConnectError::Io(_) => LOST.to_string(),
    }
}

/// Runs until the connection ends, or until nobody listens.
async fn pass_on((client, mut views): Connection, news: &watch::Sender<Arc<Player>>) {
    let mut here = Here::new(client, views.borrow_and_update().clone());
    loop {
        news.send_replace(Arc::new(Player::Here(Box::new(here.clone()))));
        tokio::select! {
            change = views.changed() => if change.is_err() { return },
            () = news.closed() => return,
        }
        here = here.with(views.borrow_and_update().clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_wait_is_longer_up_to_a_limit() {
        let waits = std::iter::successors(Some(FIRST_WAIT), |wait| Some(longer(*wait)));
        let seconds: Vec<u64> = waits.take(6).map(|wait| wait.as_secs()).collect();
        assert_eq!(seconds, [1, 2, 4, 8, 10, 10]);
    }
}
