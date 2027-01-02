mod common;

use carbon_cli::auth::Token;
use carbon_cli::mcp::{ClientOptions, Compat, McpClient, McpError};
use carbon_cli::session::Session;
use common::{CARBON_TOOLS, Mock, Reply, SESSION, TOKEN, echo};
use serde_json::json;

fn client(url: &str, ignore_version: bool) -> McpClient {
    McpClient::new(ClientOptions {
        endpoint: url.to_string(),
        token: Some(Token::new(TOKEN).unwrap()),
        debug: false,
        ignore_version,
    })
    .unwrap()
}

#[tokio::test]
async fn initialize_then_session_header_on_every_later_request() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, false);
    let v = c
        .call_tool("trees.get", json!({"path_or_id": "x"}))
        .await
        .unwrap();
    assert_eq!(v["tool"], "trees.get");
    assert_eq!(c.session_id().as_deref(), Some(SESSION));

    let reqs = mock.requests();
    let methods: Vec<&str> = reqs.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/call"
        ]
    );
    assert!(!reqs[0].headers.contains_key("mcp-session-id"));
    assert_eq!(reqs[0].body["params"]["clientInfo"]["name"], "carbon");
    for r in &reqs[1..] {
        assert_eq!(
            r.headers.get("mcp-session-id").map(String::as_str),
            Some(SESSION)
        );
        assert_eq!(
            r.headers.get("mcp-protocol-version").map(String::as_str),
            Some("2025-06-18")
        );
    }
    for r in &reqs {
        let accept = r.headers.get("accept").unwrap();
        assert!(accept.contains("application/json") && accept.contains("text/event-stream"));
        assert_eq!(
            r.headers.get("authorization").map(String::as_str),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    assert!(
        reqs[1].body.get("id").is_none(),
        "a notification carries no id"
    );
}

#[tokio::test]
async fn event_stream_responses_are_parsed() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .sse(true)
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, false);
    let v = c
        .call_tool("lanes.get", json!({"label": "a/b"}))
        .await
        .unwrap();
    assert_eq!(v["arguments"]["label"], "a/b");
}

#[tokio::test]
async fn a_tool_the_server_does_not_list_is_refused_before_calling() {
    let mock = Mock::builder()
        .tools(&["trees.get", "lanes.get"])
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, false);
    let e = c.call_tool("archives.push", json!({})).await.unwrap_err();
    assert!(
        matches!(e, McpError::UnknownTool(ref t) if t == "archives.push"),
        "{e}"
    );
    assert!(mock.tool_calls().is_empty());
}

#[tokio::test]
async fn tools_on_the_second_page_are_found() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, false);
    let last = CARBON_TOOLS[CARBON_TOOLS.len() - 1];
    assert_eq!(c.list_tools().await.unwrap().len(), CARBON_TOOLS.len());
    c.call_tool(last, json!({})).await.unwrap();
}

#[tokio::test]
async fn underscored_tool_names_resolve() {
    let mock = Mock::builder()
        .tools(&["trees_get", "trees_apply_patch"])
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, false);
    c.call_tool("trees.apply_patch", json!({})).await.unwrap();
    assert_eq!(mock.tool_calls()[0].0, "trees_apply_patch");
}

#[tokio::test]
async fn tool_errors_carry_the_servers_sentence() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| common::handler(|_, _| Reply::Error("No tree at repos/nope.".into())))
        .await;
    let c = client(&mock.url, false);
    let e = c.call_tool("trees.get", json!({})).await.unwrap_err();
    assert_eq!(e.to_string(), "trees.get: No tree at repos/nope.");
}

#[tokio::test]
async fn a_refused_token_is_an_auth_error() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| echo())
        .await;
    let c = McpClient::new(ClientOptions {
        endpoint: mock.url.clone(),
        token: Some(Token::new("wrong").unwrap()),
        debug: false,
        ignore_version: false,
    })
    .unwrap();
    let e = c.list_tools().await.unwrap_err();
    assert!(e.is_auth(), "{e}");
}

#[tokio::test]
async fn a_session_puts_the_workspace_on_every_call() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .start(|_, _| echo())
        .await;
    let s = Session::new(client(&mock.url, false), "ws-1", Some("main".into()));
    s.call("trees.get", json!({"path_or_id": "x"}))
        .await
        .unwrap();
    s.call("lanes.get", json!({"label": "l", "workspace": "other"}))
        .await
        .unwrap();
    s.call("cuts.list", serde_json::Value::Null).await.unwrap();
    let calls = mock.tool_calls();
    assert_eq!(calls.len(), 3);
    for (_, args) in calls {
        assert_eq!(args["workspace"], "ws-1");
        assert_eq!(args["instance"], "main");
    }
}

async fn verdict_for(server_version: Option<&str>, ignore: bool) -> Result<Compat, McpError> {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(server_version)
        .start(|_, _| echo())
        .await;
    let c = client(&mock.url, ignore);
    c.version_check().await.map(|(_, v)| v)
}

fn bump(delta: (i64, i64, i64)) -> String {
    let (ma, mi, pa) = carbon_cli::mcp::parse_semver(carbon_cli::mcp::MCP_API_VERSION).unwrap();
    format!(
        "{}.{}.{}",
        ma as i64 + delta.0,
        (mi as i64 + delta.1).max(0),
        (pa as i64 + delta.2).max(0)
    )
}

// carbon-scm ADR-0009, Update of 2026-12-20 (zaru ITEM-1058): the Carbon MCP
// API version a server implements is the initialize result's
// _meta["carbon-scm.com/api"]; serverInfo.version is the server's own.
#[tokio::test]
async fn the_api_version_is_read_from_initialize_meta_not_server_info() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .server_info_version(Some("1.0.0"))
        .start(|_, _| echo())
        .await;
    let (server, v) = client(&mock.url, false).version_check().await.unwrap();
    assert_eq!(server.as_deref(), Some(carbon_cli::mcp::MCP_API_VERSION));
    assert!(matches!(v, Compat::Equal { .. }), "{v:?}");
}

#[tokio::test]
async fn a_server_answering_only_server_info_version_advertises_no_api_version() {
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(None)
        .server_info_version(Some(carbon_cli::mcp::MCP_API_VERSION))
        .start(|_, _| echo())
        .await;
    let (server, v) = client(&mock.url, false).version_check().await.unwrap();
    assert_eq!(server, None);
    assert_eq!(v, Compat::NotAdvertised { server: None });
}

#[tokio::test]
async fn version_equal() {
    let v = verdict_for(Some(carbon_cli::mcp::MCP_API_VERSION), false)
        .await
        .unwrap();
    assert!(matches!(v, Compat::Equal { .. }), "{v:?}");
}

#[tokio::test]
async fn version_server_newer_proceeds() {
    let v = verdict_for(Some(&bump((0, 1, 0))), false).await.unwrap();
    assert!(matches!(v, Compat::ServerNewer { .. }), "{v:?}");
}

#[tokio::test]
async fn version_server_older_proceeds() {
    // A x.0.0 has no older x.y.z; pretend the client is newer by comparing directly.
    assert!(matches!(
        carbon_cli::mcp::compat("1.2.0", &[1], Some("1.1.5")),
        Compat::ServerOlder { .. }
    ));
    let mock = Mock::builder()
        .tools(CARBON_TOOLS)
        .server_version(Some(&format!("{}-alpha", carbon_cli::mcp::MCP_API_VERSION)))
        .start(|_, _| echo())
        .await;
    // A pre-release of the same version compares equal on its numbers and proceeds.
    let c = client(&mock.url, false);
    c.call_tool("trees.get", json!({})).await.unwrap();
}

#[tokio::test]
async fn version_major_mismatch_is_refused() {
    let e = verdict_for(Some("6.0.0"), false).await.unwrap_err();
    assert!(matches!(e, McpError::Incompatible { .. }), "{e}");
    assert!(e.to_string().contains("--ignore-version"));
}

#[tokio::test]
async fn version_major_mismatch_proceeds_with_ignore_version() {
    let v = verdict_for(Some("6.0.0"), true).await.unwrap();
    assert!(matches!(v, Compat::MajorMismatch { .. }), "{v:?}");
}

/// This carbon works with servers of two MAJORs, so that people can upgrade
/// it before their server moves (ADR-0004 D4, Update of 2026-12-29). The one
/// before them and the one after are refused as ever.
#[tokio::test]
async fn servers_of_4_x_and_5_x_are_accepted_and_3_x_and_6_x_refused() {
    for server in ["4.0.0", "4.2.0", "4.99.0", "5.0.0", "5.3.1"] {
        let v = verdict_for(Some(server), false)
            .await
            .unwrap_or_else(|e| panic!("{server}: {e}"));
        assert!(
            !matches!(v, Compat::MajorMismatch { .. }),
            "{server}: {v:?}"
        );
    }
    for server in ["3.99.0", "6.0.0"] {
        let e = verdict_for(Some(server), false).await.unwrap_err();
        assert!(matches!(e, McpError::Incompatible { .. }), "{server}: {e}");
        assert!(
            e.to_string().contains(&format!(
                "the server speaks Carbon MCP API {server}, a different major version from this carbon"
            )),
            "{e}"
        );
    }
}

#[tokio::test]
async fn version_not_semver_proceeds() {
    let v = verdict_for(Some("3f9a2c1e"), false).await.unwrap();
    assert_eq!(
        v,
        Compat::NotAdvertised {
            server: Some("3f9a2c1e".into())
        }
    );
    let v = verdict_for(None, false).await.unwrap();
    assert_eq!(v, Compat::NotAdvertised { server: None });
}

/// Every server MAJOR before the oldest this carbon accepts is refused unless
/// --ignore-version (ADR-0004 D4, Update of 2026-12-29): the one just before
/// it, and 1.x.
#[tokio::test]
async fn speaks_its_own_major_and_refuses_every_one_before_the_accepted() {
    let v = verdict_for(Some(carbon_cli::mcp::MCP_API_VERSION), false)
        .await
        .unwrap();
    assert!(matches!(v, Compat::Equal { .. }), "{v:?}");
    let before = carbon_cli::mcp::MCP_API_MAJORS.iter().min().unwrap() - 1;
    let older = [
        format!("{before}.0.0"),
        format!("{before}.99.0"),
        "1.17.0".to_string(),
        "1.18.1".to_string(),
    ];
    for old in &older {
        let old = old.as_str();
        let e = verdict_for(Some(old), false).await.unwrap_err();
        assert!(matches!(e, McpError::Incompatible { .. }), "{old}: {e}");
        assert!(
            e.to_string().contains(&format!("Carbon MCP API {old}")),
            "{e}"
        );
        let v = verdict_for(Some(old), true).await.unwrap();
        assert!(matches!(v, Compat::MajorMismatch { .. }), "{old}: {v:?}");
    }
}
