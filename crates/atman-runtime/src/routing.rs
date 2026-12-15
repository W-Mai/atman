use std::fmt;

use atman_rt::ast::File;
pub use atman_rt::route::RouteMatch;

use crate::config_hub::{ConfigError, ConfigHub};

#[derive(Debug)]
pub enum RouteLoadError {
    Config(ConfigError),
    Parse(String),
}

impl fmt::Display for RouteLoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "load routes.at: {error}"),
            Self::Parse(error) => write!(f, "parse routes.at: {error}"),
        }
    }
}

impl std::error::Error for RouteLoadError {}

pub(crate) const DEFAULT_ROUTES: &str = "default_route { flow: agent }\n";

#[derive(Debug)]
pub struct RouteProgram {
    file: File,
}

impl RouteProgram {
    pub fn load(hub: &ConfigHub) -> Result<Self, RouteLoadError> {
        let source = hub.load_routes_source().map_err(RouteLoadError::Config)?;
        let file = atman_rt::parse_file(source.as_deref().unwrap_or(DEFAULT_ROUTES))
            .map_err(|error| RouteLoadError::Parse(error.to_string()))?;
        if !file.uses.is_empty() {
            return Err(RouteLoadError::Parse(
                "`use` is not allowed in routes.at".to_owned(),
            ));
        }
        Ok(Self { file })
    }

    pub fn resolve(&self, input: &str) -> Option<RouteMatch> {
        atman_rt::resolve_route(&self.file, input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub_with(source: Option<&str>) -> (tempfile::TempDir, ConfigHub) {
        let dir = tempfile::tempdir().unwrap();
        if let Some(source) = source {
            std::fs::write(dir.path().join("routes.at"), source).unwrap();
        }
        let hub = ConfigHub::from_config_dir(dir.path());
        (dir, hub)
    }

    #[test]
    fn resolves_explicit_route_before_default() {
        let (_dir, hub) = hub_with(Some(
            "route \"hello\" { flow: greet }\ndefault_route { flow: agent }\n",
        ));
        let route = RouteProgram::load(&hub)
            .unwrap()
            .resolve("hello world")
            .unwrap();
        assert_eq!(route.command, "greet");
        assert_eq!(route.args, "world");
    }

    #[test]
    fn resolves_default_route() {
        let (_dir, hub) = hub_with(Some("default_route { flow: agent }\n"));
        let route = RouteProgram::load(&hub)
            .unwrap()
            .resolve("  question  ")
            .unwrap();
        assert_eq!(route.command, "agent");
        assert_eq!(route.args, "question");
    }

    #[test]
    fn absent_file_routes_text_to_agent_without_writing() {
        let (_dir, hub) = hub_with(None);
        let input = "user_prompt=x=y \"a b\"\nsecond line";
        let route = RouteProgram::load(&hub).unwrap().resolve(input).unwrap();
        assert_eq!(route.command, "agent");
        assert_eq!(route.args, input);
        assert!(!hub.routes_at_path().exists());
    }

    #[test]
    fn existing_routes_can_omit_the_default() {
        for source in ["", "route \"hello\" { flow: greet }\n"] {
            let (_dir, hub) = hub_with(Some(source));
            assert!(RouteProgram::load(&hub).unwrap().resolve("bye").is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn dangling_routes_link_is_a_configuration_error() {
        let (_dir, hub) = hub_with(None);
        std::os::unix::fs::symlink("missing.at", hub.routes_at_path()).unwrap();
        assert!(matches!(
            RouteProgram::load(&hub),
            Err(RouteLoadError::Config(_))
        ));
    }

    #[test]
    fn unreadable_routes_surface_config_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("routes.at")).unwrap();
        let hub = ConfigHub::from_config_dir(dir.path());
        let error = RouteProgram::load(&hub).unwrap_err().to_string();
        assert!(error.contains("load routes.at"), "error: {error}");
    }

    #[test]
    fn invalid_routes_surface_parse_error() {
        let (_dir, hub) = hub_with(Some("route invalid"));
        let error = RouteProgram::load(&hub).unwrap_err().to_string();
        assert!(error.contains("parse routes.at"), "error: {error}");
    }

    #[test]
    fn routes_reject_use_declarations() {
        let (_dir, hub) = hub_with(Some("use \"./helper.at\" as helper\n"));
        let error = RouteProgram::load(&hub).unwrap_err().to_string();
        assert!(error.contains("`use` is not allowed in routes.at"));
    }

    #[test]
    fn routes_toml_is_ignored() {
        let (dir, hub) = hub_with(None);
        std::fs::write(dir.path().join("routes.toml"), "\"!\" -> echo\n").unwrap();
        let route = RouteProgram::load(&hub).unwrap().resolve("!hello").unwrap();
        assert_eq!(route.command, "agent");
        assert_eq!(route.args, "!hello");
    }
}
