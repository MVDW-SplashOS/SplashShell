//! The accounts offered on the login screen: regular users from
//! /etc/passwd (UID 1000-59999) that have a login shell, with their
//! AccountsService picture when one is set.

#[derive(Clone, Debug)]
pub struct User {
    pub name: String,
    pub display: String,
    pub icon: Option<std::path::PathBuf>,
}

pub fn list() -> Vec<User> {
    parse(&std::fs::read_to_string("/etc/passwd").unwrap_or_default())
}

fn parse(passwd: &str) -> Vec<User> {
    let mut users: Vec<User> = passwd
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split(':').collect();
            if f.len() < 7 {
                return None;
            }
            let uid: u32 = f[2].parse().ok()?;
            let shell = f[6];
            if !(1000..60000).contains(&uid)
                || shell.ends_with("nologin")
                || shell.ends_with("false")
            {
                return None;
            }
            let gecos = f[4].split(',').next().unwrap_or("").trim();
            let icon = std::path::Path::new("/var/lib/AccountsService/icons").join(f[0]);
            Some(User {
                name: f[0].to_string(),
                display: if gecos.is_empty() { f[0].to_string() } else { gecos.to_string() },
                icon: icon.is_file().then_some(icon),
            })
        })
        .collect();
    users.sort_by(|a, b| a.name.cmp(&b.name));
    users
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regular_users_with_a_shell() {
        let users = parse(
            "root:x:0:0:root:/root:/bin/bash\n\
             greeter:x:990:990:Login screen:/var/lib/greeter:/usr/sbin/nologin\n\
             zoe:x:1001:1001::/home/zoe:/bin/bash\n\
             splash:x:1000:1000:SplashOS User,,,:/home/splash:/bin/bash\n\
             daemon:x:1002:1002::/:/bin/false\n\
             nobody:x:65534:65534::/:/bin/sh\n\
             broken:x:1003\n\
             notanumber:x:abc:1::/:/bin/sh\n",
        );
        let names: Vec<_> = users.iter().map(|u| (u.name.as_str(), u.display.as_str())).collect();
        assert_eq!(names, [("splash", "SplashOS User"), ("zoe", "zoe")]);
        assert!(users.iter().all(|u| u.icon.is_none()));
    }
}
