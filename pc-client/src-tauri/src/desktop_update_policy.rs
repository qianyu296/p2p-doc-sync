//! Pure update-channel URL and version policy; no network or filesystem effects.
use reqwest::Url;
use semver::Version;

pub(super) const ENDPOINT: &str =
    "https://github.com/qianyu296/p2p-doc-sync/releases/latest/download/latest.json";
const ASSET_NAME: &str = "p2p-doc-sync-windows-x64-setup.exe";

pub(super) fn newer_stable(current: &Version, remote: &Version) -> bool {
    remote.pre.is_empty() && remote.build.is_empty() && remote > current
}

pub(super) fn exact_selected_version(
    phase: &str,
    advertised: Option<&str>,
    expected: &str,
) -> bool {
    phase == "available" && advertised == Some(expected) && !expected.is_empty()
}

pub(super) fn allowed_redirect(url: &Url) -> bool {
    // GitHub release downloads may redirect to its signed asset CDN. Never
    // follow an arbitrary host or a downgrade to plaintext HTTP.
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port_or_known_default() == Some(443)
        && match url.host_str() {
            Some("github.com") => url.path().starts_with("/qianyu296/p2p-doc-sync/releases/"),
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com") => true,
            _ => false,
        }
}

pub(super) fn allowed_asset(url: &Url, version: &str) -> bool {
    let Ok(parsed_version) = semver::Version::parse(version) else {
        return false;
    };
    parsed_version.pre.is_empty()
        && parsed_version.build.is_empty()
        && allowed_redirect(url)
        && url.host_str() == Some("github.com")
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path()
            == format!("/qianyu296/p2p-doc-sync/releases/download/v{version}/{ASSET_NAME}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_own_repo_nsis_url_only() {
        let good = "https://github.com/qianyu296/p2p-doc-sync/releases/download/v0.1.2/p2p-doc-sync-windows-x64-setup.exe";
        assert!(allowed_asset(&good.parse().unwrap(), "0.1.2"));
        for bad in [
            good.replace("https:", "http:"),
            good.replace("github.com", "github.com.evil.example"),
            good.replace("qianyu296", "another"),
            good.replace("v0.1.2", "v0.1.1"),
            good.replace("github.com", "user@github.com"),
            good.replace("github.com", "github.com:444"),
            format!("{good}?download=1"),
            format!("{good}#fragment"),
            good.replace("setup.exe", "setup.zip"),
        ] {
            assert!(!allowed_asset(&bad.parse().unwrap(), "0.1.2"), "{bad}");
        }
        assert!(!allowed_asset(&good.parse().unwrap(), "0.1.2-rc.1"));
        assert!(!allowed_asset(&good.parse().unwrap(), "0.1.2+1"));
    }

    #[test]
    fn redirects_are_https_github_release_only() {
        assert!(allowed_redirect(&ENDPOINT.parse().unwrap()));
        assert!(allowed_redirect(
            &"https://release-assets.githubusercontent.com/path?sig=x"
                .parse()
                .unwrap()
        ));
        assert!(!allowed_redirect(
            &"https://github.com/other/repo/releases/a".parse().unwrap()
        ));
        assert!(!allowed_redirect(
            &"http://release-assets.githubusercontent.com/path"
                .parse()
                .unwrap()
        ));
        assert!(!allowed_redirect(
            &"https://release-assets.githubusercontent.com.evil.test/path"
                .parse()
                .unwrap()
        ));
    }

    #[test]
    fn rejects_downgrade_prerelease_and_version_change_between_check_and_click() {
        let current = Version::parse("0.1.2").unwrap();
        let version = |v: &str| Version::parse(v).unwrap();
        assert!(newer_stable(&current, &version("0.1.3")));
        assert!(!newer_stable(&current, &version("0.1.2")));
        assert!(!newer_stable(&current, &version("0.1.1")));
        assert!(!newer_stable(&current, &version("0.1.3-rc.1")));
        assert!(!newer_stable(&current, &version("0.1.3+1")));
        assert!(exact_selected_version("available", Some("0.1.3"), "0.1.3"));
        assert!(!exact_selected_version("available", Some("0.1.4"), "0.1.3"));
        assert!(!exact_selected_version(
            "downloading",
            Some("0.1.3"),
            "0.1.3"
        ));
        assert!(!exact_selected_version("available", Some(""), ""));
    }
}
