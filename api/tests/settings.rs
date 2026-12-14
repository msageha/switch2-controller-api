//! 環境変数で書く設定 (README「設定」)。誤った値は、API を起動する前に失敗させる。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use proptest::prelude::*;
use switch2_controller_api::settings::{InvalidSettingError, Settings};

fn settings_from(variables: &[(&str, &str)]) -> Result<Settings, InvalidSettingError> {
    Settings::from_variables(|name| {
        variables
            .iter()
            .find(|(variable, _)| *variable == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

#[test]
fn invalid_value_is_rejected() {
    for (name, value) in [
        ("SWITCH_ADDRESS", "AA:BB:CC:DD:EE"),
        ("RETRY_INTERVAL", "9.9"),
        ("RETRY_INTERVAL", "inf"),
        ("ALLOWED_HOSTS", "switch2.local:8000"),
        ("ALLOWED_HOSTS", "http://switch2.local"),
        ("FORWARDED_ALLOW_IPS", "proxy.local"),
    ] {
        assert!(settings_from(&[(name, value)]).is_err(), "{name}={value}");
    }
}

#[test]
fn values_at_the_limits_are_accepted() {
    let settings = settings_from(&[("SWITCH_ADDRESS", "aa:bb:cc:dd:ee:ff"), ("RETRY_INTERVAL", "10")]).expect("valid");
    assert_eq!(settings.retry_interval, Duration::from_secs(10));
}

#[test]
fn allowed_hosts_are_comma_separated_and_ignore_case_and_a_trailing_dot() {
    let settings = settings_from(&[("ALLOWED_HOSTS", " Switch2.local , pi.lan. ")]).expect("valid");
    assert_eq!(
        settings.allowed_hosts,
        BTreeSet::from(["switch2.local".to_owned(), "pi.lan".to_owned()])
    );
}

#[test]
fn state_directory_is_the_one_systemd_gives() {
    // unit の StateDirectory= を、systemd は環境変数 STATE_DIRECTORY で渡す
    let settings = settings_from(&[("STATE_DIRECTORY", "/var/lib/switch2-controller-api")]).expect("valid");
    assert_eq!(
        settings.state_directory,
        Some(PathBuf::from("/var/lib/switch2-controller-api"))
    );
}

#[test]
fn empty_values_mean_the_defaults() {
    let settings = settings_from(&[
        ("SWITCH_ADDRESS", ""),
        ("RETRY_INTERVAL", ""),
        ("ALLOWED_HOSTS", ""),
        ("FORWARDED_ALLOW_IPS", ""),
    ])
    .expect("valid");
    assert_eq!(settings.switch_address, None);
    assert_eq!(settings.retry_interval, Duration::from_secs(60));
    assert!(settings.allowed_hosts.is_empty());
    assert!(
        settings
            .forwarded_allow_ips
            .allows("127.0.0.1".parse().expect("an address"))
    );
}

#[test]
fn forwarded_proto_is_trusted_only_from_the_listed_addresses_and_networks() {
    let settings =
        settings_from(&[("FORWARDED_ALLOW_IPS", "192.0.2.10, 198.51.100.0/24, 2001:db8::/32")]).expect("valid");
    for (address, trusted) in [
        ("192.0.2.10", true),
        ("192.0.2.11", false),
        ("198.51.100.200", true),
        ("198.51.101.1", false),
        ("::ffff:192.0.2.10", true),
        ("2001:db8::1", true),
        ("2001:db9::1", false),
        ("127.0.0.1", false),
    ] {
        let address = address.parse().expect("an address");
        assert_eq!(settings.forwarded_allow_ips.allows(address), trusted, "{address}");
    }
    let any = settings_from(&[("FORWARDED_ALLOW_IPS", "*")]).expect("valid");
    assert!(
        any.forwarded_allow_ips
            .allows("203.0.113.1".parse().expect("an address"))
    );
}

fn octet() -> impl Strategy<Value = String> {
    "[0-9A-Fa-f]{2}"
}

/// 16 進 2 桁を : で区切って 6 つ並べた形でない address。数が違う・2 桁でない・16 進でない文字を含む・区切りが : でない。
fn malformed_addresses() -> impl Strategy<Value = String> {
    let wrong_count = prop_oneof![
        prop::collection::vec(octet(), 1..=5),
        prop::collection::vec(octet(), 7..=8)
    ]
    .prop_map(|octets| octets.join(":"));
    let wrong_digit = (
        prop::collection::vec(octet(), 6),
        0usize..6,
        prop_oneof!["[0-9A-Fa-f]?[g-zG-Z][0-9A-Fa-f]?", "[0-9A-Fa-f]|[0-9A-Fa-f]{3}"],
    )
        .prop_map(|(mut octets, at, digit)| {
            octets[at] = digit;
            octets.join(":")
        });
    let wrong_separator = (
        prop::collection::vec(octet(), 6),
        prop::sample::select(vec!["-", ".", " ", ""]),
    )
        .prop_map(|(octets, separator)| octets.join(separator));
    prop_oneof![wrong_count, wrong_digit, wrong_separator]
}

fn host_name() -> impl Strategy<Value = String> {
    "[a-z0-9]([a-z0-9-]{0,8}[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]{0,8}[a-z0-9])?){0,3}"
}

/// `name` を、大文字と小文字・末尾の dot・前後の空白を変えて書いたもの。
fn written_host_name(name: String) -> impl Strategy<Value = String> {
    let length = name.len();
    (
        prop::collection::vec(any::<bool>(), length),
        any::<bool>(),
        "[ \t]{0,2}",
        "[ \t]{0,2}",
    )
        .prop_map(move |(upper, dot, before, after)| {
            let cased: String = name
                .chars()
                .zip(upper)
                .map(|(character, upper)| {
                    if upper {
                        character.to_ascii_uppercase()
                    } else {
                        character
                    }
                })
                .collect();
            format!("{before}{cased}{}{after}", if dot { "." } else { "" })
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(100))]

    #[test]
    fn retry_interval_of_10_seconds_or_more_is_accepted(seconds in prop_oneof![Just(10.0), 10.0..1e300f64]) {
        let settings = settings_from(&[("RETRY_INTERVAL", &seconds.to_string())]);
        prop_assert!(settings.is_ok());
        // 書いた秒数 (Duration で表せないほど長ければ、表せる最長) が設定になる
        prop_assert_eq!(
            settings.expect("valid").retry_interval,
            Duration::try_from_secs_f64(seconds).unwrap_or(Duration::MAX)
        );
    }

    #[test]
    fn retry_interval_under_10_seconds_is_rejected(
        seconds in prop_oneof![Just(9.999_999_999_999_998), -1e300..10.0f64, Just(f64::NEG_INFINITY)],
    ) {
        prop_assert!(settings_from(&[("RETRY_INTERVAL", &seconds.to_string())]).is_err());
    }

    #[test]
    fn bluetooth_address_in_either_case_is_accepted(octets in prop::collection::vec(octet(), 6)) {
        let address = octets.join(":");
        let configured = settings_from(&[("SWITCH_ADDRESS", &address)]).expect("valid").switch_address;
        prop_assert_eq!(configured.map(|address| address.to_string()), Some(address.to_uppercase()));
    }

    #[test]
    fn bluetooth_address_without_six_hexadecimal_octets_is_rejected(address in malformed_addresses()) {
        prop_assert!(settings_from(&[("SWITCH_ADDRESS", &address)]).is_err());
    }

    #[test]
    fn allowed_hosts_are_comma_separated_names_regardless_of_case_and_trailing_dot(
        (names, written) in prop::collection::vec(host_name(), 1..=4).prop_flat_map(|names| {
            let written: Vec<_> = names.iter().cloned().map(written_host_name).collect();
            (Just(names), written)
        }),
    ) {
        let settings = settings_from(&[("ALLOWED_HOSTS", &written.join(","))]).expect("valid");
        prop_assert_eq!(settings.allowed_hosts, names.into_iter().collect::<BTreeSet<_>>());
    }

    #[test]
    fn allowed_host_with_a_port_a_scheme_or_a_path_is_rejected(
        (names, at, broken) in prop::collection::vec(host_name(), 1..=4).prop_flat_map(|names| {
            let count = names.len();
            (Just(names), 0..count).prop_flat_map(|(names, at)| {
                let name = names[at].clone();
                let broken = prop_oneof![
                    any::<u16>().prop_map({ let name = name.clone(); move |port| format!("{name}:{port}") }),
                    prop::sample::select(vec!["http", "https"]).prop_map({ let name = name.clone(); move |scheme| format!("{scheme}://{name}") }),
                    "/[a-z0-9]{0,8}".prop_map(move |path| format!("{name}{path}")),
                ];
                (Just(names), Just(at), broken)
            })
        }),
    ) {
        let mut names = names;
        names[at] = broken;
        prop_assert!(settings_from(&[("ALLOWED_HOSTS", &names.join(","))]).is_err());
    }
}
