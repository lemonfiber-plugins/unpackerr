//! Unpackerr, told which curators to watch by the configuration it reads when it starts,
//! and heard about its work through the events it posts.
//!
//! The adapter writes `unpackerr.conf` into Unpackerr's configuration directory, which it
//! shares, through the kit's shared-directory helper and owner-only, because it carries
//! each curator's key. Its first line carries the digest of the rest, so a file whose
//! digest no longer holds and that is not the default Unpackerr's image writes is
//! someone's own: it is named in the refusal and never written over. Unpackerr takes a
//! configuration once it starts again, which the core does when told so. One written
//! already is left as it is, so the time it was written says whether Unpackerr, which says
//! how long it has run, started since and runs with it, or has a start owed to it.

pub mod config;
pub mod events;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use lemonfiber_adapter_kit::guarding::own;
use lemonfiber_adapter_kit::shared::{Shared, SharedName, Unshared};
use lemonfiber_ports::service::{Applied, Curated, Extracting, Extraction, Failure};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use self::config::{Hook, Refused};
use self::events::Events;
use crate::adapter::{IMAGE_DEFAULTS, METRICS};

/// `$what` said of `$file`, named where it is one of these, as one fixed sentence.
macro_rules! of_file {
    ($file:expr, $what:literal) => {
        match $file {
            "unpackerr.conf" => concat!("unpackerr.conf", $what),
            "lemonfiber-webhook.tmpl" => concat!("lemonfiber-webhook.tmpl", $what),
            _ => concat!("a file in Unpackerr's directory", $what),
        }
    };
}

/// What a failure names Unpackerr as.
const SERVICE: &str = "Unpackerr";

/// The file Unpackerr reads its configuration from, in its configuration directory.
pub const CONFIGURATION: &str = "unpackerr.conf";

/// The template Unpackerr writes each event with, beside it.
pub const TEMPLATE: &str = "lemonfiber-webhook.tmpl";

/// What the first line of a configuration the adapter wrote starts with, before the
/// digest of the rest.
const MARK: &str = "# lemonfiber wrote this; sha256 ";

/// Where Unpackerr finds the template, as it sees its configuration directory.
const TEMPLATE_AS_SEEN: &str = "/config/lemonfiber-webhook.tmpl";

/// The mode of the configuration, which carries every curator's key: Unpackerr's alone.
const SECRET: u32 = 0o600;

/// The mode of the files beside it, which carry nothing secret.
const READABLE: u32 = 0o644;

/// The bytes of randomness a token is minted from.
const TOKEN_BYTES: usize = 32;

/// The series of its metrics that says for how many seconds it has run.
const RUNNING_FOR: &str = "unpackerr_uptime_seconds_total ";

/// How long Unpackerr may take to answer its metrics.
const ANSWERED_WITHIN: Duration = Duration::from_secs(3);

/// One Unpackerr, told what to watch through its configuration directory.
pub struct Unpackerr {
    directory: PathBuf,
    hook: String,
    metrics: String,
    events: Arc<Events>,
}

#[derive(Deserialize)]
struct Written {
    #[serde(default)]
    webhook: Vec<Posted>,
}

#[derive(Deserialize)]
struct Posted {
    token: String,
}

impl Unpackerr {
    /// The Unpackerr whose configuration directory is shared at `directory`, posting its
    /// events to `hook`: proved by the token the configuration last written carries, or
    /// by one minted now where none was written.
    ///
    /// # Errors
    ///
    /// Where the operating system gave no randomness to mint a token from.
    pub async fn at(directory: &Path, hook: &str) -> Result<Self, getrandom::Error> {
        let unpackerr = Self {
            directory: directory.to_path_buf(),
            hook: hook.to_owned(),
            metrics: METRICS.to_owned(),
            events: Arc::new(Events::new(String::new())),
        };
        let token = match unpackerr.written_token().await {
            Some(token) => token,
            None => minted()?,
        };
        Ok(Self {
            events: Arc::new(Events::new(token)),
            ..unpackerr
        })
    }

    /// The same Unpackerr, answering its metrics at `metrics`.
    #[must_use]
    pub fn measured_at(self, metrics: String) -> Self {
        Self { metrics, ..self }
    }

    /// What Unpackerr has said about its work.
    #[must_use]
    pub fn events(&self) -> Arc<Events> {
        Arc::clone(&self.events)
    }

    /// Whether Unpackerr's configuration directory is there to write.
    pub async fn answers(&self) -> bool {
        tokio::fs::metadata(&self.directory)
            .await
            .is_ok_and(|held| held.is_dir())
    }

    /// The token the configuration last written carries, where it is the one written.
    async fn written_token(&self) -> Option<String> {
        let held = self.read(CONFIGURATION).await.ok()??;
        toml::from_str::<Written>(ours(&held)?)
            .ok()?
            .webhook
            .into_iter()
            .next()
            .map(|posted| posted.token)
    }

    /// What `file` holds, or none where it is not there.
    async fn read(&self, file: &str) -> Result<Option<String>, Failure> {
        Shared::at(&self.directory)
            .read(&SharedName::new(file).map_err(unshared)?)
            .await
            .map_err(unshared)?
            .map(|bytes| {
                String::from_utf8(bytes).map_err(|_| refused(of_file!(file, " is not text")))
            })
            .transpose()
    }

    /// Write `contents` to `file` with `mode`, in one step.
    async fn put(&self, file: &str, contents: String, mode: u32) -> Result<(), Failure> {
        Shared::at(&self.directory)
            .write(
                &SharedName::new(file).map_err(unshared)?,
                contents.into_bytes(),
                mode,
            )
            .await
            .map_err(unshared)
    }

    /// Whether `configuration` and the template are what is written already.
    async fn holds(&self, configuration: &str) -> Result<bool, Failure> {
        Ok(
            self.read(CONFIGURATION).await?.as_deref() == Some(configuration)
                && self.read(TEMPLATE).await?.as_deref() == Some(events::TEMPLATE),
        )
    }

    /// Whether Unpackerr started since the configuration was written, so it runs with it;
    /// not where its metrics do not say how long it has run.
    async fn started_since(&self) -> bool {
        let asked = SystemTime::now();
        let Some(running) = self.running_for().await else {
            return false;
        };
        let written = tokio::fs::metadata(self.directory.join(CONFIGURATION)).await;
        let written = written.and_then(|held| held.modified());
        written
            .ok()
            .zip(asked.checked_sub(running))
            .is_some_and(|(written, started)| started > written)
    }

    /// How long Unpackerr has run, as its metrics say it.
    async fn running_for(&self) -> Option<Duration> {
        let client = lemonfiber_adapter_kit::web::client_builder().build().ok()?;
        let asked = client.get(&self.metrics).timeout(ANSWERED_WITHIN);
        let said = asked.send().await.ok()?.text().await.ok()?;
        let seconds = said
            .lines()
            .find_map(|line| line.strip_prefix(RUNNING_FOR))?;
        Duration::try_from_secs_f64(seconds.trim().parse().ok()?).ok()
    }

    /// Whether the configuration is someone's own: neither one the adapter wrote nor the
    /// default Unpackerr's image writes.
    async fn edited(&self) -> Result<bool, Failure> {
        let Some(held) = self.read(CONFIGURATION).await? else {
            return Ok(false);
        };
        let digest = hex::encode(Sha256::digest(held.as_bytes()));
        Ok(ours(&held).is_none() && !IMAGE_DEFAULTS.contains(&digest.as_str()))
    }
}

#[async_trait]
impl Extracting for Unpackerr {
    async fn watch(&self, curators: &[Curated]) -> Result<Applied, Failure> {
        let configuration = config::rendered(
            curators,
            &Hook {
                url: &self.hook,
                template: TEMPLATE_AS_SEEN,
                token: self.events.token(),
            },
        )
        .map_err(|why| said(&why))?;
        if self.edited().await? {
            return Err(refused(
                "unpackerr.conf was changed by hand, so it is left as it is",
            ));
        }
        let configuration = marked(&configuration);
        if self.holds(&configuration).await? {
            return Ok(if self.started_since().await {
                Applied::Now
            } else {
                Applied::OnRestart
            });
        }
        self.put(TEMPLATE, events::TEMPLATE.to_owned(), READABLE)
            .await?;
        self.put(CONFIGURATION, configuration, SECRET).await?;
        Ok(Applied::OnRestart)
    }

    async fn working(&self) -> Result<Vec<Extraction>, Failure> {
        Ok(self.events.working())
    }
}

/// A token minted from the operating system's randomness, as hexadecimal.
///
/// # Errors
///
/// Where the operating system gave no randomness.
fn minted() -> Result<String, getrandom::Error> {
    let mut bytes = [0_u8; TOKEN_BYTES];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

/// `configuration`, its first line carrying the digest of the rest.
fn marked(configuration: &str) -> String {
    format!(
        "{MARK}{}\n{configuration}",
        hex::encode(Sha256::digest(configuration.as_bytes()))
    )
}

/// The configuration under the first line of `held`, where `held` is one the adapter
/// wrote and nobody has changed since.
fn ours(held: &str) -> Option<&str> {
    let (first, rest) = held.split_once('\n')?;
    let written = first.strip_prefix(MARK)?;
    (written == hex::encode(Sha256::digest(rest.as_bytes()))).then_some(rest)
}

/// What a refusal of a curator says.
fn said(why: &Refused) -> Failure {
    match why {
        Refused::Kind(_) => Failure::Unsupported {
            service: SERVICE.to_owned(),
            detail: own("Unpackerr watches no curator filing this kind of media"),
            behind: None,
        },
        Refused::Address(_) => refused("a curator's address is not http or https"),
        Refused::Key => refused("a curator's key is not letters and digits"),
        Refused::Folder(_) => refused("a folder to watch is not an absolute path"),
    }
}

/// A refusal for `why`, a sentence of the adapter's own.
fn refused(why: &'static str) -> Failure {
    Failure::Refused {
        service: SERVICE.to_owned(),
        detail: own(why),
    }
}

/// A file in Unpackerr's configuration directory that could not be reached: a link or
/// a file that is not plain is refused by name, and a directory that is not there to
/// read or write leaves Unpackerr unavailable.
fn unshared(why: Unshared) -> Failure {
    match why {
        Unshared::Failed(..) => Failure::Unavailable {
            service: SERVICE.to_owned(),
        },
        Unshared::Large(file) => {
            refused(of_file!(file.as_str(), " is larger than the adapter reads"))
        }
        Unshared::Linked(file) | Unshared::Named(file) => {
            refused(of_file!(file.as_str(), " is a link or not a plain file"))
        }
    }
}

#[cfg(test)]
mod tests;
