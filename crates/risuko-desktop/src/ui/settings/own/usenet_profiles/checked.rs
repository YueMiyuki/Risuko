use super::Login;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Tls,
    StartTls,
    Plain,
}

impl Security {
    pub const ALL: [Self; 3] = [Self::Tls, Self::StartTls, Self::Plain];

    pub const fn stored(self) -> &'static str {
        match self {
            Self::Tls => "implicit-tls",
            Self::StartTls => "starttls",
            Self::Plain => "plain",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Tls => "preferences.usenet-tls",
            Self::StartTls => "preferences.usenet-starttls",
            Self::Plain => "preferences.usenet-plain",
        }
    }

    pub const fn port(self) -> u16 {
        match self {
            Self::Tls => 563,
            Self::StartTls | Self::Plain => 119,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    Password,
    Anonymous,
}

// What is known about the login saved for this profile
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Saved {
    Yes,
    No,
    Unknown,
}

pub enum Plain {
    Refused,
    Allowed,
}

pub struct Typed {
    pub name: String,
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
    pub priority: String,
    pub connections: String,
}

pub fn checked(
    typed: &Typed,
    security: Security,
    plain: &Plain,
    auth: Auth,
    saved: Saved,
) -> Result<(u16, i32, u32, Login), &'static str> {
    if typed.name.is_empty() {
        return Err("preferences.usenet-validation-name");
    }
    if typed.host.is_empty() {
        return Err("preferences.usenet-validation-host");
    }
    let port = typed.port.parse().ok().filter(|port| *port > 0);
    let port = port.ok_or("preferences.usenet-validation-port")?;
    if security == Security::Plain && matches!(plain, Plain::Refused) {
        return Err("preferences.usenet-validation-plain");
    }
    let priority = typed.priority.parse().ok();
    let priority = priority.filter(|priority| (0..=999).contains(priority));
    let priority = priority.ok_or("preferences.usenet-validation-priority")?;
    let connections = typed.connections.parse().ok();
    let connections = connections.filter(|count| (1..=128).contains(count));
    let connections = connections.ok_or("preferences.usenet-validation-connections")?;
    let login = match (auth, typed.user.is_empty(), typed.password.is_empty()) {
        (Auth::Anonymous, _, _) => Login::Forget,
        (Auth::Password, false, false) => Login::Save {
            user: typed.user.clone(),
            password: typed.password.clone(),
        },
        (Auth::Password, true, true) => match saved {
            Saved::Yes => Login::Keep,
            Saved::Unknown => return Err("preferences.usenet-validation-credential-status"),
            Saved::No => return Err("preferences.usenet-validation-credentials"),
        },
        (Auth::Password, _, _) => return Err("preferences.usenet-validation-credentials"),
    };
    Ok((port, priority, connections, login))
}
