pub mod backend;
pub mod model;

/// Immutable authorization for launcher side effects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities {
    network: bool,
    package_mutation: bool,
    persistence: bool,
}

impl Capabilities {
    pub const fn ordinary(offline: bool) -> Self {
        Self {
            network: !offline,
            package_mutation: true,
            persistence: true,
        }
    }

    pub const fn diagnostic() -> Self {
        Self {
            network: false,
            package_mutation: false,
            persistence: false,
        }
    }

    pub const fn is_diagnostic(self) -> bool {
        !self.network && !self.package_mutation && !self.persistence
    }

    pub const fn allows_network(self) -> bool {
        self.network
    }

    pub const fn allows_package_mutation(self) -> bool {
        self.package_mutation
    }

    pub const fn allows_persistence(self) -> bool {
        self.persistence
    }

    pub fn require_network(self) -> Result<(), String> {
        if self.network {
            Ok(())
        } else {
            Err("Network access is disabled.".into())
        }
    }

    pub fn require_package_mutation(self) -> Result<(), String> {
        if self.package_mutation {
            Ok(())
        } else {
            Err("Package and external-process actions are disabled.".into())
        }
    }

    pub fn require_persistence(self) -> Result<(), String> {
        if self.persistence {
            Ok(())
        } else {
            Err("State persistence is disabled.".into())
        }
    }
}

pub fn allowed_redirect(previous: &reqwest::Url, next: &reqwest::Url) -> bool {
    fn controlled(url: &reqwest::Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && (matches!(host, "github.com" | "api.github.com")
                || host.ends_with(".githubusercontent.com"))
    }
    controlled(previous) && controlled(next)
}

pub fn redirect_action(attempt: reqwest::redirect::Attempt) -> reqwest::redirect::Action {
    let previous = attempt.previous();
    let Some(last) = previous.last() else {
        return attempt.stop();
    };
    if previous.len() > 10 || !allowed_redirect(last, attempt.url()) {
        attempt.stop()
    } else {
        attempt.follow()
    }
}

#[cfg(test)]
mod tests {
    use super::Capabilities;

    #[test]
    fn ordinary_policy_allows_all_side_effects() {
        let policy = Capabilities::ordinary(false);
        assert!(policy.allows_network());
        assert!(policy.allows_package_mutation());
        assert!(policy.allows_persistence());
    }

    #[test]
    fn ordinary_offline_policy_disables_only_network() {
        let policy = Capabilities::ordinary(true);
        assert!(!policy.allows_network());
        assert!(policy.allows_package_mutation());
        assert!(policy.allows_persistence());
    }

    #[test]
    fn diagnostic_policy_disables_every_side_effect() {
        let policy = Capabilities::diagnostic();
        assert!(!policy.allows_network());
        assert!(!policy.allows_package_mutation());
        assert!(!policy.allows_persistence());
        assert!(policy.require_network().is_err());
        assert!(policy.require_package_mutation().is_err());
        assert!(policy.require_persistence().is_err());
        assert!(!policy.allows_network());
        assert!(!policy.allows_package_mutation());
        assert!(!policy.allows_persistence());
    }
}
