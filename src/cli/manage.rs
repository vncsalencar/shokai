//! `shokai connection …` and `shokai project …`: the connections screen's
//! list and forms, as commands.

use std::io::{BufRead as _, IsTerminal as _};
use std::time::Instant;

use anyhow::{Context as _, Result, bail};

use super::output::{Table, print_json};
use super::{AddArgs, ConnectionCommand, ConnectionFields, EditArgs, ProjectCommand, Target};
use crate::connections::{Project, SavedConnection, Store, default_name, secrets};
use crate::db::{ConnectParams, SshTunnel};

pub fn connection(command: ConnectionCommand) -> Result<()> {
    match command {
        ConnectionCommand::List(json) => list(json.json),
        ConnectionCommand::Show { connection, json } => show(&connection, json.json),
        ConnectionCommand::Add(args) => add(*args),
        ConnectionCommand::Edit(args) => edit(*args),
        ConnectionCommand::Remove { connection } => remove(&connection),
        ConnectionCommand::Test(target) => test(&target.connection),
    }
}

fn store() -> Result<Store> {
    let store = Store::load_default();
    if let Some(warning) = &store.warning {
        eprintln!("warning: {warning}");
    }
    Ok(store)
}

fn list(json: bool) -> Result<()> {
    let store = store()?;
    let connections = store.connections();
    if json {
        return print_json(&connections);
    }
    if connections.is_empty() {
        eprintln!("No saved connections. Add one with `shokai connection add <url>`.");
        return Ok(());
    }
    let mut table = Table::new(["NAME", "ENGINE", "WHERE", "TAG", "ID"]);
    for c in connections {
        table.push([
            c.name.clone(),
            c.kind().label().to_string(),
            c.summary(),
            tag_label(c),
            c.id.clone(),
        ]);
    }
    table.print();
    Ok(())
}

fn tag_label(c: &SavedConnection) -> String {
    match c.tag {
        crate::connections::Tag::None => String::new(),
        tag => tag.label().to_string(),
    }
}

fn show(name: &str, json: bool) -> Result<()> {
    let store = store()?;
    let saved = store.find(name)?;
    if json {
        return print_json(saved);
    }
    let params = saved.params();
    let mut rows: Vec<(&str, String)> = vec![
        ("Name", saved.name.clone()),
        ("Id", saved.id.clone()),
        ("Engine", saved.kind().label().to_string()),
    ];
    if saved.kind().is_file() {
        rows.push(("File", params.path.clone()));
    } else {
        rows.push(("Host", params.host.clone()));
        if let Some(port) = params.port {
            rows.push(("Port", port.to_string()));
        }
        if !params.socket.is_empty() {
            rows.push(("Socket", params.socket.clone()));
        }
        rows.push(("User", params.user.clone()));
        rows.push(("Database", params.database.clone()));
        rows.push(("TLS", format!("{:?}", params.ssl)));
        if let Some(ssh) = &params.ssh {
            rows.push(("SSH", ssh.host.clone()));
        }
        rows.push((
            "Password",
            if saved.save_password {
                "kept in the credential store"
            } else {
                "asked each time"
            }
            .into(),
        ));
    }
    rows.push(("Tag", saved.tag.label().to_string()));
    rows.push(("Safety", saved.safety().label().to_string()));
    for (key, value) in &params.options {
        rows.push(("Option", format!("{key}={value}")));
    }
    for (key, value) in rows.into_iter().filter(|(_, v)| !v.is_empty()) {
        println!("{key:>9}  {value}");
    }
    Ok(())
}

/// The first line of standard input, for `--password-stdin`.
fn read_password() -> Result<String> {
    if std::io::stdin().is_terminal() {
        bail!("--password-stdin reads the password from a pipe, e.g. `echo $PW | shokai …`");
    }
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .context("couldn't read the password from standard input")?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Applies the flags over parameters, as the form's fields would.
fn apply_fields(params: &mut ConnectParams, fields: &ConnectionFields) -> Result<()> {
    if let Some(driver) = fields.driver
        && driver != params.kind
    {
        let mut fresh = ConnectParams::new(driver);
        fresh.user = std::mem::take(&mut params.user);
        fresh.password = std::mem::take(&mut params.password);
        fresh.database = std::mem::take(&mut params.database);
        if !params.host.is_empty() && !driver.is_file() {
            fresh.host = std::mem::take(&mut params.host);
        }
        *params = fresh;
    }
    let set = |target: &mut String, value: &Option<String>| {
        if let Some(value) = value {
            *target = value.trim().to_string();
        }
    };
    set(&mut params.host, &fields.host);
    set(&mut params.user, &fields.user);
    set(&mut params.database, &fields.database);
    set(&mut params.path, &fields.file);
    set(&mut params.socket, &fields.socket);
    set(&mut params.tls.ca, &fields.tls_ca);
    set(&mut params.tls.cert, &fields.tls_cert);
    set(&mut params.tls.key, &fields.tls_key);
    if fields.port.is_some() {
        params.port = fields.port;
    }
    if let Some(ssl) = fields.ssl {
        params.ssl = ssl;
    }
    if let Some(host) = &fields.ssh_host {
        if host.trim().is_empty() {
            params.ssh = None;
        } else {
            params.ssh.get_or_insert_with(SshTunnel::default).host = host.trim().to_string();
        }
    }
    if fields.ssh_port.is_some() || fields.ssh_user.is_some() || fields.ssh_key.is_some() {
        let Some(ssh) = params.ssh.as_mut() else {
            bail!("--ssh-port, --ssh-user and --ssh-key need --ssh-host");
        };
        if fields.ssh_port.is_some() {
            ssh.port = fields.ssh_port;
        }
        set(&mut ssh.user, &fields.ssh_user);
        set(&mut ssh.key_path, &fields.ssh_key);
    }
    for option in &fields.options {
        let Some((key, value)) = option.split_once('=') else {
            bail!("options are key=value: {option}");
        };
        let (key, value) = (key.trim(), value.trim());
        if value.is_empty() {
            params.options.remove(key);
        } else {
            params.options.insert(key.to_string(), value.to_string());
        }
    }
    if fields.password_stdin {
        params.password = read_password()?;
    }
    if params.tls.cert.is_empty() != params.tls.key.is_empty() {
        bail!("a client certificate needs its key, and a key its certificate");
    }
    if params.kind.is_file() {
        if params.path.is_empty() {
            bail!("a {} connection needs --file", params.kind.label());
        }
    } else if params.host.is_empty() && params.socket.is_empty() {
        bail!("a {} connection needs --host", params.kind.label());
    }
    Ok(())
}

fn add(args: AddArgs) -> Result<()> {
    let mut params = match &args.url {
        Some(url) => ConnectParams::parse(url)?,
        None => {
            let Some(driver) = args.fields.driver else {
                bail!("give a URL, or --driver with the settings");
            };
            ConnectParams::new(driver)
        }
    };
    apply_fields(&mut params, &args.fields)?;
    let name = args
        .name
        .clone()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| default_name(&params));
    let tag = args.fields.tag.map(Into::into).unwrap_or_default();
    let mut saved = SavedConnection::new(name, tag, &params, !args.fields.no_save_password);
    if let Some(safety) = args.fields.safety {
        saved.safety = safety.into();
    }
    if args.test {
        let started = Instant::now();
        let connection = super::connect(None, params.clone())?;
        eprintln!(
            "Connected to {} in {} ms.",
            connection.describe(),
            started.elapsed().as_millis()
        );
    }
    let mut store = store()?;
    store.upsert(saved.clone())?;
    store_secrets(&saved, &params)?;
    eprintln!("Saved “{}” ({}).", saved.name, saved.id);
    println!("{}", saved.id);
    Ok(())
}

fn edit(args: EditArgs) -> Result<()> {
    let mut store = store()?;
    let mut saved = store.find(&args.connection)?.clone();
    let mut params = match &args.url {
        Some(url) => ConnectParams::parse(url)?,
        None => saved.params(),
    };
    apply_fields(&mut params, &args.fields)?;
    saved.set_params(&params);
    if let Some(name) = args
        .name
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
    {
        saved.name = name;
    }
    if let Some(tag) = args.fields.tag {
        saved.tag = tag.into();
    }
    if let Some(safety) = args.fields.safety {
        saved.safety = safety.into();
    }
    if args.fields.no_save_password {
        saved.save_password = false;
    } else if args.save_password {
        saved.save_password = true;
    }
    store.upsert(saved.clone())?;
    store_secrets(&saved, &params)?;
    eprintln!("Saved “{}”.", saved.name);
    Ok(())
}

/// Keeps the credential store in step with the connection, as the form
/// does: a new password replaces the stored one; no password leaves it.
fn store_secrets(saved: &SavedConnection, params: &ConnectParams) -> Result<()> {
    let ssh_secret = params.ssh.as_ref().map(|s| s.secret.as_str()).unwrap_or("");
    if saved.save_password && params.password.is_empty() && ssh_secret.is_empty() {
        return Ok(());
    }
    if saved.save_password {
        if !params.password.is_empty() {
            secrets::set_password(&saved.id, &params.password)?;
        }
        if !ssh_secret.is_empty() {
            secrets::set_password(&saved.ssh_secret_id(), ssh_secret)?;
        } else if !saved.has_ssh() {
            secrets::delete_password(&saved.ssh_secret_id())?;
        }
    } else {
        // Best effort, as in `remove`: on a machine with no credential store,
        // such as a server reached over SSH, there is nothing to delete, and
        // `--no-save-password` is how connections get saved there.
        secrets::delete_password(&saved.id).ok();
        secrets::delete_password(&saved.ssh_secret_id()).ok();
    }
    Ok(())
}

fn remove(name: &str) -> Result<()> {
    let mut store = store()?;
    let saved = store.find(name)?.clone();
    store.remove(&saved.id)?;
    secrets::delete_password(&saved.id).ok();
    secrets::delete_password(&saved.ssh_secret_id()).ok();
    eprintln!("Deleted “{}”.", saved.name);
    Ok(())
}

fn test(name: &str) -> Result<()> {
    let target = Target::resolve(name)?;
    let started = Instant::now();
    let connection = target.connect()?;
    println!(
        "Connected to {} in {} ms.",
        connection.describe(),
        started.elapsed().as_millis()
    );
    Ok(())
}

pub fn project(command: ProjectCommand) -> Result<()> {
    let mut store = store()?;
    match command {
        ProjectCommand::List(json) => {
            let projects = store.projects();
            if json.json {
                return print_json(&projects);
            }
            if projects.is_empty() {
                eprintln!(
                    "No projects. Create one with `shokai project create <name> <connection>…`."
                );
                return Ok(());
            }
            let mut table = Table::new(["NAME", "CONNECTIONS", "ID"]);
            for project in projects {
                let names: Vec<String> = store
                    .project_connections(project)
                    .into_iter()
                    .map(|c| c.name)
                    .collect();
                table.push([project.name.clone(), names.join(", "), project.id.clone()]);
            }
            table.print();
        }
        ProjectCommand::Show { project, json } => {
            let project = store.find_project(&project)?;
            let members = store.project_connections(project);
            if json.json {
                return print_json(&serde_json::json!({
                    "id": project.id,
                    "name": project.name,
                    "connections": members,
                }));
            }
            println!("{} ({})", project.name, project.id);
            let mut table = Table::new(["NAME", "ENGINE", "WHERE", "ID"]);
            for c in members {
                table.push([
                    c.name.clone(),
                    c.kind().label().to_string(),
                    c.summary(),
                    c.id.clone(),
                ]);
            }
            table.print();
        }
        ProjectCommand::Create { name, connections } => {
            let ids = member_ids(&store, &connections)?;
            let project = Project::new(name.trim().to_string(), ids);
            if project.name.is_empty() {
                bail!("give the project a name");
            }
            store.upsert_project(project.clone())?;
            eprintln!("Created “{}”.", project.name);
            println!("{}", project.id);
        }
        ProjectCommand::Add {
            project,
            connections,
        } => {
            let mut project = store.find_project(&project)?.clone();
            for id in member_ids(&store, &connections)? {
                if !project.connections.contains(&id) {
                    project.connections.push(id);
                }
            }
            store.upsert_project(project.clone())?;
            eprintln!(
                "“{}” has {}.",
                project.name,
                plural(project.connections.len())
            );
        }
        ProjectCommand::Remove {
            project,
            connections,
        } => {
            let mut project = store.find_project(&project)?.clone();
            let ids = member_ids(&store, &connections)?;
            project.connections.retain(|id| !ids.contains(id));
            store.upsert_project(project.clone())?;
            eprintln!(
                "“{}” has {}.",
                project.name,
                plural(project.connections.len())
            );
        }
        ProjectCommand::Rename { project, name } => {
            let mut project = store.find_project(&project)?.clone();
            let name = name.trim();
            if name.is_empty() {
                bail!("give the project a name");
            }
            project.name = name.to_string();
            store.upsert_project(project)?;
        }
        ProjectCommand::Delete { project } => {
            let project = store.find_project(&project)?.clone();
            store.remove_project(&project.id)?;
            eprintln!(
                "Deleted “{}”. Its connections are still saved.",
                project.name
            );
        }
    }
    Ok(())
}

fn member_ids(store: &Store, names: &[String]) -> Result<Vec<String>> {
    names
        .iter()
        .map(|name| store.find(name).map(|c| c.id.clone()))
        .collect()
}

fn plural(count: usize) -> String {
    format!("{count} connection{}", if count == 1 { "" } else { "s" })
}
