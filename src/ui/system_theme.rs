//! Follows the desktop's light/dark setting on Linux, where winit reports no window
//! theme on X11. Reads the freedesktop settings portal and listens for changes.

use std::time::Duration;

use eframe::egui::{self, ThemePreference};
use zbus::export::ordered_stream::OrderedStreamExt;
use zbus::{Connection, OwnedVariant, Proxy, Variant, connection};

const CALL_TIMEOUT: Duration = Duration::from_secs(2);
const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE: &str = "org.freedesktop.portal.Settings";
const NAMESPACE: &str = "org.freedesktop.appearance";
const KEY: &str = "color-scheme";

/// The portal's color-scheme decides: 1 dark, 2 light, 0 (no preference) light, as
/// the freedesktop spec intends and as Linux Mint reports its light mode. A dark GTK
/// theme name still wins over "no preference", and is all there is without a portal.
fn scheme_to_preference(portal: Option<u32>, gtk_theme: Option<&str>) -> Option<ThemePreference> {
    let gtk_dark = gtk_theme.map(|name| name.to_ascii_lowercase().contains("dark"));
    match portal {
        Some(1) => Some(ThemePreference::Dark),
        Some(2) => Some(ThemePreference::Light),
        _ if gtk_dark == Some(true) => Some(ThemePreference::Dark),
        Some(_) => Some(ThemePreference::Light),
        None => gtk_dark.map(|_| ThemePreference::Light),
    }
}

fn gtk_theme_name() -> Option<String> {
    // GTK itself lives on the tray thread, so only the environment is consulted here.
    std::env::var("GTK_THEME").ok().filter(|s| !s.is_empty())
}

fn apply(ctx: &egui::Context, portal: Option<u32>) {
    let gtk = gtk_theme_name();
    let Some(pref) = scheme_to_preference(portal, gtk.as_deref()) else {
        log::debug!("system theme: unknown (portal {portal:?}); keeping the default");
        return;
    };
    let source = if portal.is_some() { "portal" } else { "gtk" };
    log::debug!(
        "system theme: {} ({source})",
        if pref == ThemePreference::Dark {
            "dark"
        } else {
            "light"
        }
    );
    super::theme::set_system_dark(ctx, pref == ThemePreference::Dark);
}

/// The portal wraps the setting in a variant (`ReadOne` returns `v` holding `v`
/// holding `u`), so unwrap nested variants down to the number.
fn value_to_scheme(value: OwnedVariant) -> Option<u32> {
    scheme_from_value(&value)
}

fn scheme_from_value(value: &Variant<'_>) -> Option<u32> {
    match value {
        Variant::U32(n) => Some(*n),
        Variant::Variant(inner) => scheme_from_value(inner),
        _ => None,
    }
}

pub fn start(ctx: &egui::Context) {
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("system-theme".into())
        .spawn(move || watch(&ctx));
    if let Err(e) = spawned {
        log::debug!("system theme thread: {e}");
    }
}

fn watch(ctx: &egui::Context) {
    zbus::block_on(async {
        let Some(proxy) = portal().await else {
            apply(ctx, None);
            return;
        };
        // Subscribe before reading so a change in between is not lost.
        let signals = proxy.receive_signal("SettingChanged").await;
        apply(ctx, read_scheme(&proxy).await);
        let Ok(mut signals) = signals else {
            return;
        };
        while let Some(message) = signals.next().await {
            let Ok((namespace, key, value)) = message
                .body()
                .deserialize::<(String, String, OwnedVariant)>()
            else {
                continue;
            };
            if namespace == NAMESPACE && key == KEY {
                apply(ctx, value_to_scheme(value));
            }
        }
    });
}

async fn portal() -> Option<Proxy<'static>> {
    let conn: Connection = connection::Builder::session()
        .method_timeout(CALL_TIMEOUT)
        .build()
        .await
        .map_err(|e| log::debug!("system theme bus: {e}"))
        .ok()?;
    Proxy::new(&conn, DEST, PATH, IFACE)
        .await
        .map_err(|e| log::debug!("system theme portal: {e}"))
        .ok()
}

async fn read_scheme(proxy: &Proxy<'_>) -> Option<u32> {
    match proxy
        .call::<_, _, OwnedVariant>("ReadOne", &(NAMESPACE, KEY))
        .await
    {
        Ok(v) => value_to_scheme(v),
        Err(e) => {
            log::debug!("system theme read: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_variants_unwrap_to_the_scheme() {
        let nested = Variant::Variant(Box::new(Variant::Variant(Box::new(Variant::U32(1)))));
        assert_eq!(scheme_from_value(&nested), Some(1));
        assert_eq!(scheme_from_value(&Variant::U32(2)), Some(2));
        assert_eq!(scheme_from_value(&Variant::from("dark")), None);
    }

    #[test]
    fn portal_value_wins() {
        assert_eq!(
            scheme_to_preference(Some(1), None),
            Some(ThemePreference::Dark)
        );
        assert_eq!(
            scheme_to_preference(Some(2), Some("Mint-Y-Dark")),
            Some(ThemePreference::Light)
        );
    }

    #[test]
    fn gtk_name_is_the_fallback() {
        assert_eq!(
            scheme_to_preference(Some(0), Some("Mint-Y-Dark-Aqua")),
            Some(ThemePreference::Dark)
        );
        assert_eq!(
            scheme_to_preference(None, Some("Mint-Y")),
            Some(ThemePreference::Light)
        );
        assert_eq!(scheme_to_preference(None, None), None);
    }

    #[test]
    fn no_preference_means_light_and_explicit_light_beats_a_dark_theme_name() {
        assert_eq!(
            scheme_to_preference(Some(0), None),
            Some(ThemePreference::Light)
        );
        assert_eq!(
            scheme_to_preference(Some(2), Some("Mint-Y-Dark-Aqua")),
            Some(ThemePreference::Light)
        );
        assert_eq!(
            scheme_to_preference(Some(1), None),
            Some(ThemePreference::Dark)
        );
    }
}
