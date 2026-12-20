//! Which app a name means: a package id as it is, else the one installed package whose id holds the name. Android
//! has no cheap way to read an app's label over adb, so a package id is the app's name here (plan decision 2).

/// What lists the installed packages, one `package:<id>` line each
pub const LIST_PACKAGES: &str = "pm list packages";

/// Whether `app` is written as a package id (a dot and no space), as the iOS daemon takes a bundle id
/// (`ictl-device/src/apps.rs` `looks_like_bundle_id`): taken as it is, installed or not
pub fn looks_like_package(app: &str) -> bool {
    app.contains('.') && !app.contains(' ')
}

/// The packages in the output of [`LIST_PACKAGES`]
pub fn parse_packages(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.trim().strip_prefix("package:")).filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

/// The package `app` means among `installed`: a package id is taken as it is (spelled as installed when it is), any
/// other name is a part of exactly one package's id, in any case. `Err` says why there is none: no package holds it
/// (the iOS daemon's words), or several do (which)
pub fn resolve_app(installed: &[String], app: &str) -> Result<String, String> {
    if let Some(p) = installed.iter().find(|p| p.eq_ignore_ascii_case(app)) {
        return Ok(p.clone());
    }
    if looks_like_package(app) {
        return Ok(app.to_owned());
    }
    let needle = app.to_lowercase();
    let matches: Vec<&String> = installed.iter().filter(|p| p.to_lowercase().contains(&needle)).collect();
    match matches[..] {
        [one] => Ok(one.clone()),
        [] => Err(ictl_l10n::trf!(
            "找不到名为 \"{app}\" 的 App,用 iphone_list_apps 查看",
            "No app named \"{app}\"; see iphone_list_apps"
        )),
        _ => {
            let list = matches.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ");
            Err(ictl_l10n::trf!(
                "有多个 App 的包名含有 \"{app}\"：{list}；请用完整的包名",
                "Several apps have \"{app}\" in their package id: {list}; use the full package id"
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed() -> Vec<String> {
        parse_packages(
            "package:com.android.chrome\npackage:com.google.android.youtube\npackage:com.google.android.apps.maps\n\
             package:com.example.app\n",
        )
    }

    fn en<T>(f: impl FnOnce() -> T) -> T {
        ictl_l10n::with_lang(ictl_l10n::Lang::En, f)
    }

    #[test]
    fn resolve_app_unique_substring() {
        assert_eq!(resolve_app(&installed(), "chrome"), Ok("com.android.chrome".into()));
        assert_eq!(resolve_app(&installed(), "YouTube"), Ok("com.google.android.youtube".into()));
        // a package id as it is, installed or not; spelled as installed when it is
        assert_eq!(resolve_app(&installed(), "COM.EXAMPLE.APP"), Ok("com.example.app".into()));
        assert_eq!(resolve_app(&installed(), "org.other.app"), Ok("org.other.app".into()));
        assert_eq!(
            en(|| resolve_app(&installed(), "telegram")),
            Err("No app named \"telegram\"; see iphone_list_apps".into())
        );
    }

    #[test]
    fn resolve_app_ambiguous_is_error() {
        let e = en(|| resolve_app(&installed(), "google")).unwrap_err();
        assert_eq!(
            e,
            "Several apps have \"google\" in their package id: com.google.android.youtube, \
             com.google.android.apps.maps; use the full package id"
        );
    }

    #[test]
    fn packages_are_read_from_pm() {
        assert_eq!(parse_packages("package:a.b\r\n\npackage:\nnoise\npackage:c.d"), ["a.b", "c.d"]);
    }
}
