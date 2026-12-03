//! Putting the `shokai` command on the `PATH`, from the app or from the
//! command line. Each platform does it its own way:
//!
//! - macOS: a link in `/usr/local/bin`, which every shell has on its path,
//!   to the binary inside the app. Writing there may need an administrator,
//!   which the app asks for with the system's password prompt, as VS Code's
//!   "Install 'code' command" does.
//! - Linux and other Unix: a link in `~/.local/bin`, the XDG place for a
//!   user's commands, which most distributions put on the path.
//! - Windows: the folder holding `shokai.exe` added to the user's `Path`,
//!   which new terminals pick up.
//!
//! A link follows the binary, so updating the app updates the command.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

/// Where the command went, and anything left for the user to do.
pub struct Installed {
    pub path: PathBuf,
    /// Set when one more step is needed, such as adding a folder to the
    /// path or opening a new terminal.
    pub note: Option<String>,
}

/// The binary the command should run: the AppImage rather than its
/// temporary mount, and never a copy macOS is running from a quarantine
/// folder, which disappears when the app quits.
fn binary() -> Result<PathBuf> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Ok(appimage.into());
    }
    let exe = std::env::current_exe().context("couldn't find Shōkai's own binary")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    if exe.to_string_lossy().contains("/AppTranslocation/") {
        bail!(
            "macOS is running Shōkai from a temporary copy. Move it to Applications, open it from \
             there, and try again"
        );
    }
    Ok(exe)
}

#[cfg(unix)]
fn home() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .context("couldn't find the home folder")
}

/// Where the link goes, in order of preference.
#[cfg(unix)]
fn link_dirs() -> Result<Vec<PathBuf>> {
    let user = home()?.join(".local/bin");
    Ok(if cfg!(target_os = "macos") {
        vec![PathBuf::from("/usr/local/bin"), user]
    } else {
        vec![user]
    })
}

/// Whether a folder is on the path shells start with. Apps opened from the
/// Finder get a short path of their own, so macOS also reads the system's
/// list, where `/usr/local/bin` is.
fn on_path(dir: &Path) -> bool {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if cfg!(target_os = "macos") {
        let mut files = vec![PathBuf::from("/etc/paths")];
        if let Ok(entries) = std::fs::read_dir("/etc/paths.d") {
            files.extend(entries.flatten().map(|e| e.path()));
        }
        for file in files {
            if let Ok(text) = std::fs::read_to_string(file) {
                dirs.extend(text.lines().map(|l| PathBuf::from(l.trim())));
            }
        }
    }
    let same = |a: &Path, b: &Path| {
        let a = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
        let b = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
        if cfg!(windows) {
            a.to_string_lossy()
                .eq_ignore_ascii_case(&b.to_string_lossy())
        } else {
            a == b
        }
    };
    dirs.iter().any(|d| same(d, dir))
}

/// Where the command is installed, if it is, pointing at this binary.
#[cfg(unix)]
pub fn status() -> Option<PathBuf> {
    let binary = binary().ok()?;
    link_dirs().ok()?.into_iter().find_map(|dir| {
        let link = dir.join("shokai");
        let target = std::fs::read_link(&link).ok()?;
        let target = dir.join(target);
        (target.canonicalize().ok()? == binary.canonicalize().ok()?).then_some(link)
    })
}

/// Links the command to this binary. `ask_admin` lets macOS show its
/// password prompt when `/usr/local/bin` isn't writable; without it, the
/// link goes to `~/.local/bin` instead.
#[cfg(unix)]
pub fn install(ask_admin: bool) -> Result<Installed> {
    let binary = binary()?;
    let dirs = link_dirs()?;
    let mut last_error = None;
    for (index, dir) in dirs.iter().enumerate() {
        let link = dir.join("shokai");
        match link_to(&binary, &link) {
            Ok(()) => return Ok(installed(link)),
            Err(error) => {
                let denied = error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
                // The system folder needs an administrator; ask, rather
                // than fall back to a folder that isn't on the path.
                if denied && index == 0 && cfg!(target_os = "macos") && ask_admin {
                    admin_link(&binary, &link)?;
                    return Ok(installed(link));
                }
                if !denied {
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no folder to install into")))
}

#[cfg(unix)]
fn installed(link: PathBuf) -> Installed {
    let dir = link.parent().unwrap_or(Path::new("/")).to_path_buf();
    let note = (!on_path(&dir)).then(|| {
        format!(
            "{} isn't on your PATH yet. Add this line to your shell's profile \
             (~/.zshrc, ~/.bashrc or ~/.profile), then open a new terminal:\n\
             export PATH=\"{}:$PATH\"",
            dir.display(),
            dir.display()
        )
    });
    Installed { path: link, note }
}

/// Makes `link` point at `binary`, replacing an older link but never a
/// file that isn't one.
#[cfg(unix)]
fn link_to(binary: &Path, link: &Path) -> Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(link) {
        if !meta.file_type().is_symlink() {
            bail!(
                "{} already exists and isn't a link; remove it first",
                link.display()
            );
        }
        std::fs::remove_file(link)?;
    }
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::os::unix::fs::symlink(binary, link)?;
    Ok(())
}

/// Runs a shell command as an administrator, behind the system's password
/// prompt.
#[cfg(target_os = "macos")]
fn as_admin(script: &str) -> Result<()> {
    let applescript = format!(
        "do shell script \"{}\" with prompt \"Shōkai wants to install the shokai command.\" \
         with administrator privileges",
        script.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let output = std::process::Command::new("osascript")
        .args(["-e", &applescript])
        .output()
        .context("couldn't run osascript")?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error.contains("-128") {
        bail!("cancelled");
    }
    bail!("{}", error.trim())
}

#[cfg(target_os = "macos")]
fn admin_link(binary: &Path, link: &Path) -> Result<()> {
    let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    let dir = link.parent().unwrap_or(Path::new("/usr/local/bin"));
    // Only a link is ever replaced, as `link_to` does.
    as_admin(&format!(
        "mkdir -p {dir} && if [ -e {link} ] && [ ! -L {link} ]; then echo 'not a link' >&2; exit 1; fi; ln -sfn {binary} {link}",
        dir = quote(dir),
        link = quote(link),
        binary = quote(binary),
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn admin_link(_: &Path, _: &Path) -> Result<()> {
    unreachable!("only macOS installs into a system folder")
}

/// Removes the link, asking for an administrator on macOS when needed.
#[cfg(unix)]
pub fn uninstall(ask_admin: bool) -> Result<Option<PathBuf>> {
    let Some(link) = status() else {
        return Ok(None);
    };
    match std::fs::remove_file(&link) {
        Ok(()) => Ok(Some(link)),
        #[cfg(target_os = "macos")]
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && ask_admin => {
            let quoted = format!("'{}'", link.display().to_string().replace('\'', "'\\''"));
            as_admin(&format!("rm -f {quoted}"))?;
            Ok(Some(link))
        }
        Err(error) => {
            let _ = ask_admin;
            Err(error).with_context(|| format!("couldn't remove {}", link.display()))
        }
    }
}

/// The folder `shokai.exe` is in.
#[cfg(windows)]
fn exe_dir() -> Result<PathBuf> {
    binary()?
        .parent()
        .map(Path::to_path_buf)
        .context("couldn't find the folder Shōkai is in")
}

/// Runs PowerShell without a window, with the folder in `SHOKAI_DIR` so
/// no path is ever quoted into the script.
#[cfg(windows)]
fn powershell(script: &str, dir: &Path) -> Result<String> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("SHOKAI_DIR", dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("couldn't run PowerShell")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The user's `Path`, as saved, which this process's own may predate.
#[cfg(windows)]
fn user_path_has(dir: &Path) -> Result<bool> {
    let found = powershell(
        "$p = [Environment]::GetEnvironmentVariable('Path', 'User'); \
         [bool](($p -split ';') | Where-Object { $_.TrimEnd('\\') -ieq $env:SHOKAI_DIR.TrimEnd('\\') })",
        dir,
    )?;
    Ok(found.eq_ignore_ascii_case("true"))
}

#[cfg(windows)]
pub fn status() -> Option<PathBuf> {
    let dir = exe_dir().ok()?;
    (on_path(&dir) || user_path_has(&dir).unwrap_or(false)).then(|| dir.join("shokai.exe"))
}

/// Adds the folder holding `shokai.exe` to the user's `Path`. Setting it
/// through .NET tells running programs, so new terminals see it.
#[cfg(windows)]
pub fn install(_ask_admin: bool) -> Result<Installed> {
    let dir = exe_dir()?;
    if !user_path_has(&dir)? {
        powershell(
            "$p = [Environment]::GetEnvironmentVariable('Path', 'User'); \
             $parts = @(($p -split ';') | Where-Object { $_ -ne '' }) + $env:SHOKAI_DIR; \
             [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')",
            &dir,
        )?;
    }
    Ok(Installed {
        path: dir.join("shokai.exe"),
        note: Some(format!(
            "Open a new terminal to use it. The command runs Shōkai from {}, so if you move \
             Shōkai, install the command again.",
            dir.display()
        )),
    })
}

#[cfg(windows)]
pub fn uninstall(_ask_admin: bool) -> Result<Option<PathBuf>> {
    let dir = exe_dir()?;
    if !user_path_has(&dir)? {
        return Ok(None);
    }
    powershell(
        "$p = [Environment]::GetEnvironmentVariable('Path', 'User'); \
         $parts = @(($p -split ';') | Where-Object { $_ -ne '' -and $_.TrimEnd('\\') -ine $env:SHOKAI_DIR.TrimEnd('\\') }); \
         [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')",
        &dir,
    )?;
    Ok(Some(dir.join("shokai.exe")))
}
