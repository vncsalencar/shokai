//! Passwords for saved connections, kept in the platform's credential store
//! under the connection's id. These calls can block (a Keychain prompt, a
//! D-Bus round trip), so run them off the UI thread.

use anyhow::{Context as _, Result};

use crate::db::ConnectParams;

const SERVICE: &str = "dev.shokai.shokai";

fn entry(id: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, id).context("the system credential store is unavailable")
}

pub fn set_password(id: &str, password: &str) -> Result<()> {
    tracing::debug!(id, "credential store: write");
    entry(id)?
        .set_password(password)
        .context("couldn't save the password to the system credential store")
}

/// The saved password, or `None` when there is none.
pub fn password(id: &str) -> Result<Option<String>> {
    tracing::debug!(id, "credential store: read");
    match entry(id)?.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => {
            Err(error).context("couldn't read the password from the system credential store")
        }
    }
}

pub fn delete_password(id: &str) -> Result<()> {
    tracing::debug!(id, "credential store: delete");
    match entry(id)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => {
            Err(error).context("couldn't remove the password from the system credential store")
        }
    }
}

/// Fills in what the credential store keeps for a saved connection: its
/// password, and its SSH password or passphrase, where the parameters have
/// none. Blocks on the credential store.
pub fn fill_secrets(params: &mut ConnectParams, id: &str) -> Result<()> {
    if params.password.is_empty()
        && let Some(password) = password(id)?
    {
        params.password = password;
    }
    if let Some(ssh) = params.ssh.as_mut()
        && ssh.secret.is_empty()
        && let Some(secret) = password(&format!("{id}#ssh"))?
    {
        ssh.secret = secret;
    }
    Ok(())
}
