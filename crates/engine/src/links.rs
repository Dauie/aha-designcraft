//! The original project's community and source links (Help menu, About, start screen, CLI, MCP). The web edition is an
//! independent fork without a community of the original: it keeps the link to the original source only.

use serde_json::{Value, json};

/// The app's slug on getartcraft.com and GitHub.
pub const APP: &str = "designcraft";
/// The ArtCraft community Discord.
#[cfg(not(target_arch = "wasm32"))]
pub const DISCORD: &str = "https://discord.gg/artcraft";
/// The ArtCraft website.
#[cfg(not(target_arch = "wasm32"))]
pub const WEBSITE: &str = "https://getartcraft.com";
/// DesignCraft's page on the ArtCraft website.
#[cfg(not(target_arch = "wasm32"))]
pub const APP_PAGE: &str = "https://getartcraft.com/apps/designcraft";
/// DesignCraft's source repository.
pub const GITHUB: &str = "https://github.com/storytold/designcraft";
/// Where the original project takes bugs and requests.
#[cfg(not(target_arch = "wasm32"))]
pub const ISSUES: &str = "https://github.com/storytold/designcraft/issues";

/// All links as JSON (the `app.links` command).
#[cfg(target_arch = "wasm32")]
pub fn all() -> Value {
    json!({ "github": GITHUB })
}
/// All links as JSON (the `app.links` command).
#[cfg(not(target_arch = "wasm32"))]
pub fn all() -> Value {
    json!({
        "discord": DISCORD,
        "website": WEBSITE,
        "appPage": APP_PAGE,
        "github": GITHUB,
        "issues": ISSUES,
    })
}

/// A link by key (`discord`, `website`, `appPage`, `github`, `issues`).
pub fn get(key: &str) -> Option<&'static str> {
    Some(match key {
        #[cfg(not(target_arch = "wasm32"))]
        "discord" => DISCORD,
        #[cfg(not(target_arch = "wasm32"))]
        "website" => WEBSITE,
        #[cfg(not(target_arch = "wasm32"))]
        "appPage" => APP_PAGE,
        "github" => GITHUB,
        #[cfg(not(target_arch = "wasm32"))]
        "issues" => ISSUES,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_follow_the_app_slug() {
        assert!(APP_PAGE.ends_with(&format!("/apps/{APP}")));
        assert!(GITHUB.ends_with(&format!("/storytold/{APP}")));
        assert!(ISSUES.starts_with(GITHUB));
        for k in ["discord", "website", "appPage", "github", "issues"] {
            assert!(get(k).is_some_and(|u| u.starts_with("https://")), "{k}");
            assert_eq!(all()[k], get(k).unwrap());
        }
    }
}
