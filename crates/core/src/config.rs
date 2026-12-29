//! Configuração local: `api_id`/`api_hash` do próprio usuário.
//!
//! Fontes, nesta ordem: variáveis `TG_API_ID`/`TG_API_HASH`, depois o
//! arquivo `~/.config/telegram-rust/config.toml` (formato simples
//! `api_id = 123` / `api_hash = "..."`), gravado pela UI com 0600.

use std::path::PathBuf;

#[derive(Clone, Default)]
pub struct Config {
    pub api_id: Option<i32>,
    pub api_hash: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("api_id", &self.api_id)
            .field("api_hash", &self.api_hash.as_ref().map(|_| "<redigido>"))
            .finish()
    }
}

pub fn config_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("telegram-rust");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config/telegram-rust");
    }
    PathBuf::from(".telegram-rust")
}

pub fn data_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("telegram-rust");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".local/share/telegram-rust");
    }
    PathBuf::from(".telegram-rust")
}

impl Config {
    pub fn load() -> Self {
        let mut cfg = Self::from_file();
        if let Ok(id) = std::env::var("TG_API_ID") {
            if let Ok(parsed) = id.trim().parse::<i32>() {
                cfg.api_id = Some(parsed);
            }
        }
        if let Ok(hash) = std::env::var("TG_API_HASH") {
            let hash = hash.trim().to_string();
            if !hash.is_empty() {
                cfg.api_hash = Some(hash);
            }
        }
        cfg
    }

    fn from_file() -> Self {
        let path = config_dir().join("config.toml");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').trim_matches('\'');
            match key.trim() {
                "api_id" => cfg.api_id = value.parse::<i32>().ok(),
                "api_hash" if !value.is_empty() => cfg.api_hash = Some(value.to_string()),
                _ => {}
            }
        }
        cfg
    }

    pub fn is_complete(&self) -> bool {
        self.api_id.is_some() && self.api_hash.is_some()
    }

    /// Grava no config local com permissão 0600 (Unix).
    pub fn save(&self) -> std::io::Result<PathBuf> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("config.toml");
        let mut text =
            String::from("# telegram-rust — credenciais do seu app em my.telegram.org\n");
        if let Some(id) = self.api_id {
            text.push_str(&format!("api_id = {id}\n"));
        }
        if let Some(hash) = &self.api_hash {
            text.push_str(&format!("api_hash = \"{hash}\"\n"));
        }
        write_private(&path, text.as_bytes())?;
        Ok(path)
    }
}

/// Escrita atômica com 0600 no Unix.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_config() {
        let cfg = Config::parse("api_id = 12345\napi_hash = \"abc\"\n# comentário\n");
        assert_eq!(cfg.api_id, Some(12345));
        assert_eq!(cfg.api_hash.as_deref(), Some("abc"));
        assert!(cfg.is_complete());
    }

    #[test]
    fn debug_redige_hash() {
        let cfg = Config {
            api_id: Some(1),
            api_hash: Some("segredo".into()),
        };
        assert!(!format!("{cfg:?}").contains("segredo"));
    }
}
