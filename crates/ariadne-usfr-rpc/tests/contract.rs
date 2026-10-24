use ariadne_usfr_rpc::RedirectConfig;

#[test]
fn redirect_config_bincode_roundtrip() {
    let config = RedirectConfig {
        roaming_app_data: Some("C:\\redir\\roaming".into()),
        local_app_data: Some("C:\\redir\\local".into()),
        documents: Some("C:\\redir\\docs".into()),
        saved_games: None,
        local_app_data_low: Some("C:\\redir\\low".into()),
    };
    let bytes = bincode::serde::encode_to_vec(&config, bincode::config::standard()).unwrap();
    let (decoded, _): (RedirectConfig, usize) =
        bincode::serde::decode_from_slice(&bytes, bincode::config::standard()).unwrap();
    assert_eq!(config, decoded);
}

#[test]
fn default_config_bincode_roundtrip() {
    let config = RedirectConfig::default();
    let bytes = bincode::serde::encode_to_vec(&config, bincode::config::standard()).unwrap();
    let (decoded, _): (RedirectConfig, usize) =
        bincode::serde::decode_from_slice(&bytes, bincode::config::standard()).unwrap();
    assert_eq!(config, decoded);
}
