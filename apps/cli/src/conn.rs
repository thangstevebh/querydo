//! `qd conn add / edit / rename / duplicate / list / remove`.

use std::io::{self, IsTerminal, Write};

use qd_core::{Column, ConnectionConfig, Database, Row, SshHop, SshRoute, TlsConfig, Value};
use qd_engine::RowSink;
use qd_export::{CsvOptions, CsvSink, JsonLayout, JsonSink, TsvOptions, TsvSink};
use qd_store::{
    AddOptions, ConnectionStore, Environment, FolderChoice, FolderId, KEYCHAIN_NAME, KEYCHAIN_WORD,
    Listing, MissingSecret, MySqlProduct, PasswordStorage, PasswordUpdate, SERVICE,
    SavedConnection, SecretKind, StoreError, Update, Updated,
};
use secrecy::{ExposeSecret, SecretString};

use crate::cli::{ConnCommand, Format, SshArgs, pick_format, read_only_choice};
use crate::connect::{self, Prepared, blocking, keychain_prompt, store, store_failure};
use crate::exit::{Exit, Failure};
use crate::ssh::{self, HOPS, Login};
use crate::table::write_table;

pub async fn run(command: ConnCommand) -> Exit {
    let result = match command {
        ConnCommand::Add {
            name,
            url,
            ssh,
            no_test,
            env,
            read_only,
            no_read_only,
            folder,
        } => {
            let safety = Safety {
                environment: env.map(Some),
                read_only: read_only_choice(read_only, no_read_only),
            };
            add(name, &url, &ssh, no_test, safety, folder).await
        }
        ConnCommand::Edit {
            name,
            url,
            password,
            ssh,
            no_ssh,
            ssh_password,
            ssh_jump_password,
            no_test,
            env,
            no_env,
            read_only,
            no_read_only,
            folder,
            no_folder,
        } => {
            let safety = Safety {
                environment: if no_env { Some(None) } else { env.map(Some) },
                read_only: read_only_choice(read_only, no_read_only),
            };
            let change = Change {
                url: url.as_deref(),
                password,
                ssh: &ssh,
                no_ssh,
                ssh_passwords: [ssh_password, ssh_jump_password],
                no_test,
                folder: if no_folder {
                    Some(None)
                } else {
                    folder.map(Some)
                },
            };
            edit(name, change, safety).await
        }
        ConnCommand::Rename { name, new_name } => rename(name, new_name).await,
        ConnCommand::Duplicate { name, new_name } => duplicate(name, new_name).await,
        ConnCommand::List { format } => list(format),
        ConnCommand::Remove { name } => remove(name).await,
    };
    match result {
        Ok(exit) => exit,
        Err(failure) => {
            if failure.exit == Exit::Interrupted {
                eprintln!("{}", failure.message);
            } else {
                eprintln!("error: {}", failure.message);
            }
            failure.exit
        }
    }
}

/// `--env`, `--no-env`, `--read-only`, `--no-read-only`; `None` leaves a part as it is.
struct Safety {
    /// `Some(None)`: off its environment.
    environment: Option<Option<String>>,
    read_only: Option<bool>,
}

/// The environment `--env` names, without regard to case.
fn environment_named<'a>(
    environments: &'a [Environment],
    name: &str,
) -> Result<&'a Environment, Failure> {
    environments
        .iter()
        .find(|environment| environment.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| {
            let names: Vec<&str> = environments.iter().map(|e| e.name.as_str()).collect();
            Failure::new(
                Exit::Usage,
                format!(
                    "no environment named `{name}`; the environments are {}",
                    names.join(", ")
                ),
            )
        })
}

async fn environments(
    store: ConnectionStore,
) -> Result<(ConnectionStore, Vec<Environment>), Failure> {
    let (store, environments) = blocking(move || {
        let environments = store.environments();
        (store, environments)
    })
    .await;
    let environments = environments.map_err(|error| store_failure(error, ""))?;
    Ok((store, environments))
}

/// Tries the connection first, so a wrong address or password is caught now rather than in a cron
/// job; `--no-test` saves without trying. Without `--read-only` or `--no-read-only` the flag is
/// what the environment starts with. A URL without a TLS mode gets the default for its host: the
/// certificate is checked unless the host is local.
async fn add(
    name: String,
    url: &str,
    ssh: &SshArgs,
    no_test: bool,
    safety: Safety,
    folder: Option<String>,
) -> Result<Exit, Failure> {
    check_folder(folder.as_deref())?;
    let ssh = ssh::route(ssh)?;
    let (mut config, in_url) = connect::parse_url(url, |message| eprintln!("warning: {message}"))?;
    check_writes(config.kind, safety.read_only)?;
    connect::check_ssh(config.kind, ssh.is_some())?;
    config.ssh = ssh;
    let tls_defaulted = connect::default_tls(&mut config);
    qd_store::check_name(&name).map_err(|error| store_failure(error, ""))?;
    let store = store()?;
    let (store, taken) = {
        let name = name.clone();
        blocking(move || {
            let taken = store.find(&name);
            (store, taken)
        })
        .await
    };
    match taken {
        Ok(saved) => {
            return Err(store_failure(StoreError::NameTaken(saved.name), ""));
        }
        Err(StoreError::NotFound(_)) => {}
        Err(StoreError::Unreadable { skipped, .. }) => {
            return Err(store_failure(
                StoreError::NameTaken(skipped.name.unwrap_or(name)),
                "",
            ));
        }
        Err(error) => return Err(store_failure(error, "")),
    }
    let (store, environments) = environments(store).await?;
    let environment = match safety.environment.flatten() {
        Some(name) => Some(environment_named(&environments, &name)?),
        None => None,
    };
    let read_only = safety
        .read_only
        .unwrap_or_else(|| environment.is_some_and(|environment| environment.read_only));
    let environment = environment.map(|environment| environment.id);

    // A file takes no password; a QD_PASSWORD meant for another database is not saved with it.
    let file = connect::is_file(config.kind);
    let mut prepared = Prepared {
        tls_defaulted,
        ..Prepared::new(config, in_url)
    };
    let product = if no_test {
        let config = &prepared.config;
        let password = match prepared.secrets.database.take() {
            Some(password) => Some(password),
            None if !file && connect::terminal_available() => {
                let prompt = format!(
                    "{} for {} (leave empty for none): ",
                    connect::secret_word_first(config.kind),
                    connect::place(config)
                );
                Some(connect::ask_password(prompt).await?)
                    .filter(|typed: &SecretString| !typed.expose_secret().is_empty())
            }
            None => None,
        };
        for hop in HOPS {
            let secret = ssh::secret_of(&mut prepared.secrets, hop);
            if secret.is_none() {
                *secret = ask_ssh_secret(config.ssh.as_ref(), hop).await?;
            }
        }
        prepared.secrets.database = password;
        product_in_url(url)
    } else {
        MySqlProduct::from_server(&connect::try_out(&mut prepared).await?)
    };
    let Prepared {
        config, secrets, ..
    } = prepared;
    let password = secrets.database.filter(|_| !file);

    let prompt = keychain_prompt();
    let (saved, listing) = blocking(move || {
        let options = AddOptions {
            product,
            environment,
            read_only,
            ssh_secret: secrets.ssh.as_ref(),
            ssh_jump_secret: secrets.ssh_jump.as_ref(),
            folder: folder
                .as_deref()
                .map_or(FolderChoice::Top, FolderChoice::Path),
        };
        let saved = store.add(&name, &config, options, password.as_ref(), prompt)?;
        Ok((saved, after_saving(&store)))
    })
    .await
    .map_err(|error| store_failure(error, ""))?;
    eprintln!("Saved {}.", summary(&saved, &listing));
    Ok(Exit::Done)
}

/// Before anything connects: a mistyped `--folder` is no reason to ask for a password.
fn check_folder(path: Option<&str>) -> Result<(), Failure> {
    path.map_or(Ok(()), qd_store::check_folder_path)
        .map_err(|error| store_failure(error, ""))
}

/// The names [`summary`] needs. The connection is saved by now, so a file that cannot be read
/// again only leaves the names out.
fn after_saving(store: &ConnectionStore) -> Listing {
    store.list().unwrap_or_default()
}

/// `Acme/Shop`, as `--folder` takes it; empty at the top.
fn folder_path(folder: Option<FolderId>, listing: &Listing) -> String {
    let path = folder.map(|id| listing.folder_path(id)).unwrap_or_default();
    let names: Vec<&str> = path.iter().map(|folder| folder.name.as_str()).collect();
    names.join("/")
}

/// Asks for a secret the login may need, when there is a terminal; empty is none.
async fn ask_ssh_secret(
    route: Option<&SshRoute>,
    hop: SshHop,
) -> Result<Option<SecretString>, Failure> {
    match Login::of(route, hop) {
        Some(login) if login.takes_secret() && connect::terminal_available() => {
            let mut question = login.question();
            question[..1].make_ascii_uppercase();
            typed(question).await
        }
        _ => Ok(None),
    }
}

async fn typed(question: String) -> Result<Option<SecretString>, Failure> {
    let typed = connect::ask_password(format!("{question} (leave empty for none): ")).await?;
    Ok(Some(typed).filter(|typed| !typed.expose_secret().is_empty()))
}

/// Always, for a database querydo has no request that writes to; otherwise as the connection's flag
/// says, which is for the app too.
fn reads_only(saved: &SavedConnection) -> bool {
    saved.read_only || !saved.config.kind.takes_writes()
}

/// `--no-read-only` on a database that is only read would promise what querydo cannot do.
fn check_writes(kind: Database, read_only: Option<bool>) -> Result<(), Failure> {
    if read_only == Some(false) && !kind.takes_writes() {
        return Err(Failure::new(
            Exit::Usage,
            format!(
                "qd only reads {}, so --no-read-only does not apply",
                kind.name()
            ),
        ));
    }
    Ok(())
}

/// `pg (postgres://…); password in the macOS Keychain; environment Production; read-only;
/// folder Acme/Shop`
fn summary(saved: &SavedConnection, listing: &Listing) -> String {
    let word = connect::secret_word(saved.config.kind);
    let password = match saved.password {
        PasswordStorage::Keychain => format!("{word} in the {KEYCHAIN_NAME}"),
        PasswordStorage::None => format!("no {word} saved"),
    };
    let mut summary = format!("{} ({}); {password}", saved.name, saved.config.to_url());
    for (hop, through) in HOPS.into_iter().zip(["through SSH", "behind"]) {
        if let Some(login) = Login::of(saved.config.ssh.as_ref(), hop) {
            let login = login.summary(ssh::storage(saved, hop));
            summary.push_str(&format!("; {through} {login}"));
        }
    }
    if let Some(environment) = listing.environment_of(saved) {
        summary.push_str(&format!("; environment {}", environment.name));
    }
    if reads_only(saved) {
        summary.push_str("; read-only");
    }
    if saved.folder.is_some() {
        summary.push_str(&format!("; folder {}", folder_path(saved.folder, listing)));
    }
    summary
}

/// What `qd conn edit` changes besides the environment and the read-only flag.
struct Change<'a> {
    url: Option<&'a str>,
    /// `--password`: a new password.
    password: bool,
    ssh: &'a SshArgs,
    no_ssh: bool,
    /// `--ssh-password`, `--ssh-jump-password`: a new SSH password or key passphrase. In the
    /// order of [`HOPS`].
    ssh_passwords: [bool; 2],
    no_test: bool,
    /// `--folder`, `--no-folder`; `Some(None)`: in no folder.
    folder: Option<Option<String>>,
}

/// Tries the changed connection first, as `add` does, when `--url`, `--password` or an SSH flag
/// changes it; the environment, the read-only flag and the folder change without trying. The
/// password, in order: the one in `--url`; a new one with `--password`; the saved one. A password
/// that works but is not the saved one (`QD_PASSWORD`, or typed when the server asked) is saved.
/// The SSH secrets go the same way: a new one with `--ssh-password`; the saved one, unless `--ssh`
/// or `--ssh-config` replaces the SSH settings; `QD_SSH_PASSWORD`; typed when asked.
async fn edit(name: String, change: Change<'_>, safety: Safety) -> Result<Exit, Failure> {
    let warn = |message: &str| eprintln!("warning: {message}");
    check_folder(change.folder.as_ref().and_then(Option::as_deref))?;
    let new_ssh = ssh::route(change.ssh)?;
    let from_url = change
        .url
        .map(|url| connect::parse_url(url, warn))
        .transpose()?;
    let store = store()?;
    let (store, found) = blocking(move || {
        let found = store.find(&name);
        (store, found)
    })
    .await;
    let saved = found.map_err(|error| store_failure(error, "qd conn list"))?;
    let (store, environments) = environments(store).await?;
    let environment = match safety.environment {
        Some(Some(name)) => Some(Some(environment_named(&environments, &name)?.id)),
        Some(None) => Some(None),
        None => None,
    };
    let ssh_replaced = new_ssh.is_some();
    let no_test = change.no_test
        || (change.url.is_none()
            && !change.password
            && !ssh_replaced
            && !change.no_ssh
            && change.ssh_passwords == [false; 2]);
    let (mut config, in_url) = match from_url {
        Some((config, in_url)) => (config, in_url),
        None => (saved.config.clone(), None),
    };
    check_writes(config.kind, safety.read_only)?;
    connect::check_ssh(config.kind, new_ssh.is_some())?;
    let file = connect::is_file(config.kind);
    // Saved TLS settings stay unless the URL names its own: a URL that only moves the host
    // must not turn TLS off.
    if !file && config.tls == TlsConfig::default() {
        config.tls = saved.config.tls.clone();
    }
    config.ssh = match new_ssh {
        Some(ssh) => Some(ssh),
        None if change.no_ssh || file => None,
        None => saved.config.ssh.clone(),
    };
    if file && change.password {
        warn(&format!(
            "{} takes no password; --password is ignored",
            config.kind.name()
        ));
    }
    for (hop, asked) in HOPS.into_iter().zip(change.ssh_passwords) {
        if asked {
            check_takes_secret(&saved.name, config.ssh.as_ref(), hop)?;
        }
    }
    // `Some(None)`: no password from now on.
    let new: Option<Option<SecretString>> = if file {
        None
    } else if in_url.is_some() {
        Some(in_url)
    } else if change.password {
        Some(new_password(&config).await?)
    } else {
        None
    };
    let mut new_ssh_secrets: [Option<Option<SecretString>>; 2] = [None, None];
    for (hop, asked) in HOPS.into_iter().zip(change.ssh_passwords) {
        if let Some(login) = Login::of(config.ssh.as_ref(), hop).filter(|_| asked) {
            new_ssh_secrets[ssh::index(hop)] = Some(new_ssh_password(login).await?);
        }
    }

    let prompt = keychain_prompt();
    let (store, password, ssh_secrets, product) = if no_test {
        let password = match new {
            Some(secret) => secret.into(),
            None => Password::Keep,
        };
        let mut ssh_secrets = [Password::Keep, Password::Keep];
        for ((hop, new), update) in HOPS.into_iter().zip(new_ssh_secrets).zip(&mut ssh_secrets) {
            *update = match new {
                Some(secret) => secret.into(),
                None if ssh_replaced => match ssh::env_ssh_secret(config.ssh.as_ref(), hop) {
                    Some(secret) => Password::Set(secret),
                    None => ask_ssh_secret(config.ssh.as_ref(), hop).await?.into(),
                },
                None => Password::Keep,
            };
        }
        (store, password, ssh_secrets, change.url.map(product_in_url))
    } else {
        let read_password = new.is_none() && saved.password == PasswordStorage::Keychain;
        let read_ssh = HOPS.map(|hop| {
            new_ssh_secrets[ssh::index(hop)].is_none()
                && !ssh_replaced
                && config.ssh.is_some()
                && ssh::storage(&saved, hop) == PasswordStorage::Keychain
        });
        let read = saved.clone();
        let (store, stored, stored_ssh) = blocking(move || {
            let stored = read_password.then(|| store.password(&read, prompt));
            let stored_ssh = HOPS.map(|hop| {
                read_ssh[ssh::index(hop)].then(|| ssh::read_saved(&store, &read, hop, prompt))
            });
            (store, stored, stored_ssh)
        })
        .await;
        let (secret, from_keychain) = match (new.clone(), stored) {
            (Some(secret), _) => (secret, false),
            (None, Some(stored)) => {
                let secret = connect::stored_secret(&saved, stored, &warn);
                let from_keychain = secret.is_some();
                (secret.or_else(connect::env_password), from_keychain)
            }
            (None, None) => (connect::env_password(), false),
        };
        let mut prepared = Prepared::new(config.clone(), None);
        prepared.secrets.database = secret;
        prepared.refused.database = from_keychain.then(|| connect::refused_hint(&saved));
        let mut ssh_from_keychain = [false; 2];
        for (hop, stored) in HOPS.into_iter().zip(stored_ssh) {
            let at = ssh::index(hop);
            // What the environment gives is there already.
            let secret = ssh::secret_of(&mut prepared.secrets, hop);
            if let Some(new) = &new_ssh_secrets[at] {
                *secret = new.clone();
            } else if let Some(stored) = stored
                && let Some(stored) = connect::stored_ssh_secret(&saved, hop, stored, &warn)
            {
                *secret = Some(stored);
                ssh_from_keychain[at] = true;
                prepared.refused.ssh[at] = ssh::refused_hint(&saved, hop);
            }
        }
        let server = connect::try_out(&mut prepared).await?;
        let product = MySqlProduct::from_server(&server);
        let password = match (prepared.secrets.database.take(), new) {
            (Some(_), None) if from_keychain => Password::Keep,
            (Some(used), _) => Password::Set(used),
            (None, Some(None)) => Password::Remove,
            (None, _) => Password::Keep,
        };
        let ssh_secrets = HOPS.map(|hop| {
            let at = ssh::index(hop);
            let used = ssh::secret_of(&mut prepared.secrets, hop).take();
            match (used, &new_ssh_secrets[at]) {
                (Some(_), None) if ssh_from_keychain[at] => Password::Keep,
                (Some(used), _) => Password::Set(used),
                (None, Some(None)) => Password::Remove,
                (None, _) if ssh_replaced => Password::Remove,
                (None, _) => Password::Keep,
            }
        });
        (store, password, ssh_secrets, Some(product))
    };
    let name = saved.name.clone();
    // What it was until now had no use for the flag: it starts with that of its environment, as a
    // new connection does.
    let starts = !saved.config.kind.takes_writes() && config.kind.takes_writes();
    let read_only = safety.read_only.or_else(|| {
        let id = environment.unwrap_or(saved.environment)?;
        let environment = environments.iter().find(|it| it.id == id)?;
        starts.then_some(environment.read_only)
    });
    let changed = (change.url.is_some() || ssh_replaced || change.no_ssh).then_some(config);
    let left = left_behind(&saved, &password, &ssh_secrets, changed.as_ref());
    let folder = change.folder;
    let (updated, listing) = blocking(move || {
        let [ssh_secret, ssh_jump_secret] = &ssh_secrets;
        let update = Update {
            name: None,
            config: changed.as_ref(),
            product,
            password: password.as_update(),
            environment,
            read_only,
            ssh_secret: ssh_secret.as_update(),
            ssh_jump_secret: ssh_jump_secret.as_update(),
            folder: folder.as_ref().map(|path| {
                path.as_deref()
                    .map_or(FolderChoice::Top, FolderChoice::Path)
            }),
        };
        let updated = store.update(&name, update, prompt)?;
        Ok((updated, after_saving(&store)))
    })
    .await
    .map_err(|error| store_failure(error, "qd conn list"))?;
    report(updated, "Saved", &listing, &left)
}

/// The keychain accounts the edit takes off the connection, named when one cannot be deleted.
fn left_behind(
    saved: &SavedConnection,
    password: &Password,
    ssh_secrets: &[Password; 2],
    changed: Option<&ConnectionConfig>,
) -> Vec<String> {
    let mut accounts = Vec::new();
    if saved.password == PasswordStorage::Keychain && matches!(password, Password::Remove) {
        accounts.push(saved.id.password_account());
    }
    for (hop, secret) in HOPS.into_iter().zip(ssh_secrets) {
        let gone = changed.is_some_and(|config| Login::of(config.ssh.as_ref(), hop).is_none());
        if ssh::storage(saved, hop) == PasswordStorage::Keychain
            && (gone || matches!(secret, Password::Remove))
        {
            accounts.push(ssh_account(saved, hop));
        }
    }
    accounts
}

fn ssh_account(saved: &SavedConnection, hop: SshHop) -> String {
    match hop {
        SshHop::Last => saved.id.ssh_account(),
        SshHop::Jump => saved.id.ssh_jump_account(),
    }
}

/// `--ssh-password` and `--ssh-jump-password` need a login that has a secret.
fn check_takes_secret(name: &str, route: Option<&SshRoute>, hop: SshHop) -> Result<(), Failure> {
    let message = match (Login::of(route, hop), hop) {
        (Some(login), _) if login.takes_secret() => return Ok(()),
        (Some(_), SshHop::Last) => format!(
            "`{name}` logs in to SSH with the keys of the SSH agent, which takes no password"
        ),
        (Some(_), SshHop::Jump) => format!(
            "`{name}` logs in to the jump host with the keys of the SSH agent, which takes no \
             password"
        ),
        (None, SshHop::Last) => {
            format!("`{name}` does not go through SSH; give --ssh USER@HOST with --ssh-password")
        }
        (None, SshHop::Jump) => format!(
            "`{name}` goes through no jump host; give --ssh USER@HOST --ssh-jump USER@HOST with \
             --ssh-jump-password"
        ),
    };
    Err(Failure::new(Exit::Usage, message))
}

/// Saved without trying: the URL alone may say which server it is.
fn product_in_url(url: &str) -> Option<MySqlProduct> {
    MySqlProduct::from_scheme(url.trim_start().split(':').next().unwrap_or(""))
}

/// A [`PasswordUpdate`] that owns its password, to move to the store's thread.
enum Password {
    Keep,
    Set(SecretString),
    Remove,
}

/// A secret given anew; `None` is none from now on.
impl From<Option<SecretString>> for Password {
    fn from(secret: Option<SecretString>) -> Self {
        secret.map_or(Self::Remove, Self::Set)
    }
}

impl Password {
    fn as_update(&self) -> PasswordUpdate<'_> {
        match self {
            Password::Keep => PasswordUpdate::Keep,
            Password::Set(secret) => PasswordUpdate::Set(secret),
            Password::Remove => PasswordUpdate::Remove,
        }
    }
}

/// `QD_PASSWORD` when set, so a script can change the password; otherwise typed on the terminal.
async fn new_password(config: &ConnectionConfig) -> Result<Option<SecretString>, Failure> {
    if let Some(password) = connect::env_password() {
        return Ok(Some(password));
    }
    let word = connect::secret_word(config.kind);
    if !connect::terminal_available() {
        return Err(Failure::new(
            Exit::Usage,
            format!("--password needs a terminal to type the new {word}, or QD_PASSWORD"),
        ));
    }
    let prompt = format!(
        "New {word} for {} (leave empty for none): ",
        connect::place(config)
    );
    let typed = connect::ask_password(prompt).await?;
    Ok(Some(typed).filter(|typed| !typed.expose_secret().is_empty()))
}

/// The variable of the login when set; otherwise typed on the terminal.
async fn new_ssh_password(login: Login<'_>) -> Result<Option<SecretString>, Failure> {
    if let Some(secret) = connect::env_secret(login.variable()) {
        return Ok(Some(secret));
    }
    if !connect::terminal_available() {
        return Err(Failure::new(
            Exit::Usage,
            format!(
                "{} needs a terminal to type the new secret, or {}",
                login.flag(),
                login.variable()
            ),
        ));
    }
    typed(format!("New {}", login.question())).await
}

/// Never tries the connection and never touches the keychain: the password is kept by `id`.
async fn rename(name: String, new_name: String) -> Result<Exit, Failure> {
    qd_store::check_name(&new_name).map_err(|error| store_failure(error, ""))?;
    let store = store()?;
    let (updated, listing) = blocking(move || {
        let update = Update {
            name: Some(&new_name),
            ..Update::default()
        };
        let updated = store.update(&name, update, qd_store::Prompt::Never)?;
        Ok((updated, after_saving(&store)))
    })
    .await
    .map_err(|error| store_failure(error, "qd conn list"))?;
    report(updated, "Renamed to", &listing, &[])
}

/// Never tries the connection. A copy without its password is saved all the same, but with exit
/// code 1: a script must not take it for one that works.
async fn duplicate(name: String, new_name: String) -> Result<Exit, Failure> {
    qd_store::check_name(&new_name).map_err(|error| store_failure(error, ""))?;
    let store = store()?;
    let prompt = keychain_prompt();
    let (copy, listing) = blocking(move || {
        let copy = store.duplicate(&name, Some(&new_name), prompt)?;
        Ok((copy, after_saving(&store)))
    })
    .await
    .map_err(|error| store_failure(error, "qd conn list"))?;
    eprintln!("Saved {}.", summary(&copy.saved, &listing));
    if copy.missing.is_empty() {
        return Ok(Exit::Done);
    }
    Err(Failure::new(
        Exit::Failed,
        not_copied(
            &copy.saved.name,
            connect::secret_word(copy.saved.config.kind),
            &copy.missing,
        ),
    ))
}

/// `the password was not copied: …` with the command that sets it.
fn not_copied(name: &str, word: &str, missing: &[MissingSecret]) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut flags = String::new();
    for MissingSecret { secret, error } in missing {
        let (what, flag) = match secret {
            SecretKind::Password => (word, " --password"),
            SecretKind::Ssh => ("SSH secret", " --ssh-password"),
            SecretKind::SshJump => ("jump host's SSH secret", " --ssh-jump-password"),
        };
        let why = match error {
            Some(error) => format!("{KEYCHAIN_WORD}: {error}"),
            None => format!("it is no longer in the {KEYCHAIN_WORD}"),
        };
        lines.push(format!("the {what} was not copied: {why}"));
        flags.push_str(flag);
    }
    let name = in_shell(name);
    lines.push(format!("hint: enter it with `qd conn edit {name}{flags}`"));
    lines.join("\n")
}

/// `name` as a shell takes it for one word: the app names a copy `shop copy`.
fn in_shell(name: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.chars().all(plain) {
        name.to_owned()
    } else {
        format!("'{}'", name.replace('\'', r"'\''"))
    }
}

fn report(
    updated: Updated,
    done: &str,
    listing: &Listing,
    left: &[String],
) -> Result<Exit, Failure> {
    let saved = &updated.saved;
    if let Some(error) = updated.secret_left {
        return Err(Failure::new(
            Exit::Failed,
            format!(
                "saved `{}`, but a secret it no longer uses is still in the {KEYCHAIN_WORD}: \
                 {error}\n\
                 hint: {}",
                saved.name,
                delete_hint(left)
            ),
        ));
    }
    eprintln!("{done} {}.", summary(saved, listing));
    Ok(Exit::Done)
}

/// `delete it with `secret-tool clear service querydo username <id>:password``
fn delete_hint(accounts: &[String]) -> String {
    delete_hint_on(cfg!(target_os = "linux"), accounts)
}

/// The command is the system's own tool: `secret-tool` of libsecret finds an item by the two
/// attributes the Linux keychain gives it, `security` the item of macOS.
fn delete_hint_on(linux: bool, accounts: &[String]) -> String {
    let commands: Vec<String> = accounts
        .iter()
        .map(|account| {
            if linux {
                format!("`secret-tool clear service {SERVICE} username {account}`")
            } else {
                format!("`security delete-generic-password -s {SERVICE} -a {account}`")
            }
        })
        .collect();
    format!("delete it with {}", commands.join(" and "))
}

/// Never reads the keychain, so it never brings up a dialog.
fn list(format: Option<Format>) -> Result<Exit, Failure> {
    let store = store()?;
    let listing = store.list().map_err(|error| store_failure(error, ""))?;
    for skipped in listing.skipped.iter().chain(&listing.skipped_folders) {
        eprintln!("warning: {}: {skipped}", store.path().display());
    }
    let columns: Vec<Column> = [
        "name",
        "url",
        "password",
        "environment",
        "read_only",
        "id",
        "ssh",
        "folder",
    ]
    .into_iter()
    .map(|name| Column {
        name: name.to_owned(),
        type_name: "text".to_owned(),
        nullable: Some(false),
        origin: None,
    })
    .collect();
    let rows: Vec<Row> = listing
        .connections
        .iter()
        .map(|saved| {
            let password = match saved.password {
                PasswordStorage::Keychain => "keychain",
                PasswordStorage::None => "",
            };
            let environment = listing
                .environment_of(saved)
                .map(|environment| environment.name.clone());
            let read_only = if reads_only(saved) { "yes" } else { "" };
            vec![
                Value::Text(saved.name.clone()),
                Value::Text(saved.config.to_url()),
                Value::Text(password.to_owned()),
                Value::Text(environment.unwrap_or_default()),
                Value::Text(read_only.to_owned()),
                Value::Text(saved.id.to_string()),
                Value::Text(saved.config.ssh.as_ref().map(ssh::way).unwrap_or_default()),
                Value::Text(folder_path(saved.folder, &listing)),
            ]
        })
        .collect();
    let format = pick_format(format, None, io::stdout().is_terminal());
    let written = write_list(format, &columns, &rows);
    match written {
        Ok(()) => Ok(Exit::Done),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(Exit::BrokenPipe),
        Err(error) => Err(Failure::new(
            Exit::Failed,
            format!("cannot write the list: {error}"),
        )),
    }
}

fn write_list(format: Format, columns: &[Column], rows: &[Row]) -> io::Result<()> {
    let stdout = io::stdout();
    let mut sink: Box<dyn RowSink> = match format {
        Format::Table => {
            let mut out = stdout.lock();
            write_table(&mut out, columns, || rows.iter(), "", || false)?;
            return out.flush();
        }
        Format::Tsv => Box::new(TsvSink::new(stdout, TsvOptions::default())?),
        Format::Csv => Box::new(CsvSink::new(stdout, CsvOptions::default())?),
        Format::Json => Box::new(JsonSink::new(stdout, JsonLayout::Array)),
        Format::Jsonl => Box::new(JsonSink::new(stdout, JsonLayout::Lines)),
        Format::Insert => unreachable!("not a format of lists"),
    };
    sink.begin(columns)?;
    sink.rows(rows)?;
    sink.finish()
}

async fn remove(name: String) -> Result<Exit, Failure> {
    let store = store()?;
    let path = store.path();
    let prompt = keychain_prompt();
    let removal = blocking(move || store.remove(&name, prompt))
        .await
        .map_err(|error| store_failure(error, "qd conn list"))?;
    let removed = &removal.removed;
    match removal.secret_left {
        None => {
            eprintln!("Removed {}.", removed.name);
            Ok(Exit::Done)
        }
        Some(error) => {
            let mut accounts = Vec::new();
            for (storage, account) in [
                (removed.password, removed.id.password_account()),
                (removed.ssh_secret, removed.id.ssh_account()),
                (removed.ssh_jump_secret, removed.id.ssh_jump_account()),
            ] {
                if storage == PasswordStorage::Keychain {
                    accounts.push(account);
                }
            }
            let what = if accounts.len() > 1 {
                "its secrets are"
            } else if removed.password == PasswordStorage::Keychain {
                "its password is"
            } else {
                "its SSH secret is"
            };
            Err(Failure::new(
                Exit::Failed,
                format!(
                    "removed `{}` from {}, but {what} still in the {KEYCHAIN_WORD}: \
                     {error}\nhint: {}",
                    removed.name,
                    path.display(),
                    delete_hint(&accounts)
                ),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_holds_the_name_as_one_word() {
        assert_eq!(in_shell("shop-prod_2.eu"), "shop-prod_2.eu");
        assert_eq!(in_shell("shop copy"), "'shop copy'");
        assert_eq!(in_shell("a'b $(x)"), r"'a'\''b $(x)'");
    }

    #[test]
    fn a_copy_without_secrets_says_which() {
        let missing = [SecretKind::Password, SecretKind::Ssh].map(|secret| MissingSecret {
            secret,
            error: None,
        });
        assert_eq!(
            not_copied("shop copy", "password", &missing),
            format!(
                "the password was not copied: it is no longer in the {KEYCHAIN_WORD}\n\
                 the SSH secret was not copied: it is no longer in the {KEYCHAIN_WORD}\n\
                 hint: enter it with `qd conn edit 'shop copy' --password --ssh-password`"
            )
        );
        assert!(
            not_copied("shop", "password", &missing[1..])
                .ends_with("`qd conn edit shop --ssh-password`")
        );
        assert!(
            not_copied("vectors", "API key", &missing[..1])
                .starts_with("the API key was not copied: ")
        );
    }

    #[test]
    fn the_delete_hint_is_a_command_of_the_system() {
        let accounts = ["c1:password".to_owned(), "c1:ssh".to_owned()];
        assert_eq!(
            delete_hint_on(true, &accounts[..1]),
            "delete it with `secret-tool clear service querydo username c1:password`"
        );
        assert_eq!(
            delete_hint_on(true, &accounts),
            "delete it with `secret-tool clear service querydo username c1:password` and \
             `secret-tool clear service querydo username c1:ssh`"
        );
        assert_eq!(
            delete_hint_on(false, &accounts[..1]),
            "delete it with `security delete-generic-password -s querydo -a c1:password`"
        );
        assert_eq!(
            delete_hint_on(false, &accounts),
            "delete it with `security delete-generic-password -s querydo -a c1:password` and \
             `security delete-generic-password -s querydo -a c1:ssh`"
        );
    }
}
