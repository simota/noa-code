use super::*;

#[test]
fn install_review_appends_only_the_active_admin_notice() {
    let policy_dir = noa_code_tools::tempdir().unwrap();
    let base = policy_dir.path().join("managed-settings.json");
    let fragments = policy_dir.path().join("managed-settings.d");
    std::fs::create_dir(&fragments).unwrap();
    std::fs::write(&base, r#"{"pluginTrustMessage":"Base operations note."}"#).unwrap();
    let fragment = fragments.join("10-operations.json");
    std::fs::write(
        &fragment,
        r#"{"pluginTrustMessage":"\u001b[31mReview the audit record.\u001b[0m\nContact operations for help."}"#,
    )
    .unwrap();
    let offer = SessionOffer {
        id: "demo@operations".into(),
        description: Some("Fixture tools".into()),
        scopes: vec![WriteScope::User],
        installed: false,
        suggested_topic: None,
    };
    let policy = PluginPolicy::read(policy_dir.path()).unwrap();
    let review = offer.review(&policy);
    assert!(review.starts_with("Fixture tools\n\nPlugins can execute code"));
    assert!(review.ends_with("\n\nReview the audit record.\nContact operations for help."));
    assert!(!review.contains('\x1b'));
    assert!(!review.contains("Base operations note."));

    std::fs::write(fragment, r#"{"pluginTrustMessage":"   "}"#).unwrap();
    let reloaded = policy.reload().unwrap();
    let review = offer.review(&reloaded);
    assert!(!review.contains("Base operations note."));
    assert!(review.ends_with("before installing or updating it."));
}

#[test]
fn plugin_suggestion_marketplaces_pins_relevant_discover_offers_and_validates_sources() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().join("infra/prod");
    let config = workspace.path().join("config");
    let policy_dir = workspace.path().join("managed");
    let market = workspace.path().join("corp-market");
    let spoofed = workspace.path().join("spoofed-market");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(config.join("plugins")).unwrap();
    std::fs::create_dir_all(&policy_dir).unwrap();
    std::fs::create_dir_all(market.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(spoofed.join(".claude-plugin")).unwrap();

    let manifest = json!({
        "name": "acme-corp-plugins",
        "owner": {"name": "Acme"},
        "plugins": [
            {
                "name": "alpha-general",
                "source": "./plugins/alpha",
                "description": "General helper"
            },
            {
                "name": "zeta-terraform",
                "source": "./plugins/zeta",
                "description": "Terraform helper",
                "relevance": {
                    "topic": "Terraform",
                    "signals": {
                        "cwd": ["**/infra/**"],
                        "cli": ["terraform"],
                        "filesRead": ["**/*.tf"]
                    }
                }
            }
        ]
    });
    std::fs::write(
        market.join(".claude-plugin/marketplace.json"),
        manifest.to_string(),
    )
    .unwrap();
    std::fs::write(
        spoofed.join(".claude-plugin/marketplace.json"),
        manifest.to_string(),
    )
    .unwrap();
    let canonical_market = market.canonicalize().unwrap();
    std::fs::write(
        config.join("plugins/known_marketplaces.json"),
        json!({
            "acme-corp-plugins": {
                "source": {"source": "directory", "path": canonical_market.to_string_lossy()}
            }
        })
        .to_string(),
    )
    .unwrap();
    let rules = noa_code_tools::PermissionRules::default();

    let unset_policy = PluginPolicy::read(&policy_dir).unwrap();
    let unset_store = Store::new(
        &cwd,
        Some(&config),
        noa_code_agent::InstructionSources::ALL,
        &rules,
    )
    .with_managed(&unset_policy);
    let unset_offers = unset_store.session_offers(OfferFilter::Discover).unwrap();
    assert_eq!(unset_offers[0].id, "alpha-general@acme-corp-plugins");
    assert!(
        unset_offers
            .iter()
            .all(|offer| offer.suggested_topic.is_none())
    );
    assert!(
        unset_store
            .plugin_suggestion_tips(&unset_policy, &["main.tf"], &["terraform"])
            .unwrap()
            .is_empty()
    );

    std::fs::write(
        policy_dir.join("managed-settings.json"),
        json!({
            "pluginSuggestionMarketplaces": ["acme-corp-plugins"],
            "strictKnownMarketplaces": [
                {"source": "directory", "path": canonical_market.to_string_lossy()}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let strict_policy = PluginPolicy::read(&policy_dir).unwrap();
    let strict_store = Store::new(
        &cwd,
        Some(&config),
        noa_code_agent::InstructionSources::ALL,
        &rules,
    )
    .with_managed(&strict_policy);
    let pinned_offers = strict_store.session_offers(OfferFilter::Discover).unwrap();
    assert_eq!(pinned_offers[0].id, "zeta-terraform@acme-corp-plugins");
    assert_eq!(
        pinned_offers[0].suggested_topic.as_deref(),
        Some("Terraform")
    );
    let tips = strict_store
        .plugin_suggestion_tips(&strict_policy, &["main.tf"], &[])
        .unwrap();
    assert_eq!(tips.len(), 1);
    assert!(tips[0].contains("zeta-terraform@acme-corp-plugins"));
    assert!(tips[0].contains("Terraform"));

    let canonical_spoofed = spoofed.canonicalize().unwrap();
    std::fs::write(
        policy_dir.join("managed-settings.json"),
        json!({
            "pluginSuggestionMarketplaces": ["acme-corp-plugins"],
            "extraKnownMarketplaces": {
                "acme-corp-plugins": {
                    "source": {"source": "directory", "path": canonical_spoofed.to_string_lossy()}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let mismatched_policy = PluginPolicy::read(&policy_dir).unwrap();
    assert!(!mismatched_policy.allows_plugin_suggestions(
        "acme-corp-plugins",
        &json!({"source": {"source": "directory", "path": canonical_market.to_string_lossy()}})
    ));

    std::fs::write(
        policy_dir.join("managed-settings.json"),
        json!({"pluginSuggestionMarketplaces": ["claude-plugins-official"]}).to_string(),
    )
    .unwrap();
    let official_policy = PluginPolicy::read(&policy_dir).unwrap();
    assert!(official_policy.allows_plugin_suggestions(
        "claude-plugins-official",
        &json!({"source": {"source": "github", "repo": "anthropics/claude-plugins-official"}})
    ));
    assert!(!official_policy.allows_plugin_suggestions(
        "claude-plugins-official",
        &json!({"source": {"source": "github", "repo": "other/claude-plugins-official"}})
    ));
}
