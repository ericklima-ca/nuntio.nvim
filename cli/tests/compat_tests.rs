use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use nuntio::document::parse_document;
use nuntio::env::{ResolvedEnv, resolve_env};
use nuntio::error::{NuntioError, exit_code};
use nuntio::index::{NameResolution, RequestIndex, RequestSelector, select_request};
use nuntio::redact::redact_url;
use nuntio::resolver::resolve_request;
use nuntio::vars::{DEFAULT_MAX_DEPTH, interpolate_strict};
use tempfile::TempDir;

#[test]
fn parses_simple_get_and_omitted_method() {
    let doc = parse_document("GET https://api.example.com/users\nAccept: application/json\n");
    assert_eq!(doc.blocks.len(), 1);
    assert_eq!(doc.blocks[0].method, "GET");
    assert_eq!(doc.blocks[0].url, "https://api.example.com/users");
    assert_eq!(doc.blocks[0].header("accept"), Some("application/json"));

    let omitted = parse_document("https://api.example.com/users\nUser-Agent: test\n");
    assert_eq!(omitted.blocks.len(), 1);
    assert_eq!(omitted.blocks[0].method, "GET");
    assert_eq!(omitted.blocks[0].url, "https://api.example.com/users");
    assert_eq!(omitted.blocks[0].header("user-agent"), Some("test"));
}

#[test]
fn parses_multiple_blocks_methods_multiline_url_and_cookies() {
    let text = "\
@baseUrl = https://api.example.com

### First Request
GET {{baseUrl}}/one
  ?page=1
  &limit=10
Cookie: a=1
Cookie: b=2
Header-One: 1

### Second Request
POST {{baseUrl}}/two HTTP/2
Content-Type: application/json

{
  \"hello\": \"world\"
}

### Methods
PUT https://api.com/items/1

### Patch
PATCH https://api.com/items/1

### Delete
DELETE https://api.com/items/1?force=true

### Head
HEAD https://api.com/items/1

### Options
OPTIONS https://api.com/items/1
";
    let doc = parse_document(text);
    assert_eq!(doc.blocks.len(), 7);
    assert_eq!(doc.blocks[0].name.as_deref(), Some("First Request"));
    assert_eq!(doc.blocks[0].url, "{{baseUrl}}/one?page=1&limit=10");
    assert_eq!(doc.blocks[0].header("cookie"), Some("a=1; b=2"));
    assert_eq!(doc.blocks[1].method, "POST");
    assert_eq!(doc.blocks[1].http_version.as_deref(), Some("HTTP/2"));
    assert!(doc.blocks[1].body.contains("\"hello\": \"world\""));
    assert_eq!(doc.blocks[2].method, "PUT");
    assert_eq!(doc.blocks[3].method, "PATCH");
    assert_eq!(doc.blocks[4].method, "DELETE");
    assert_eq!(doc.blocks[5].method, "HEAD");
    assert_eq!(doc.blocks[6].method, "OPTIONS");
}

#[test]
fn parses_crlf_metadata_shared_body_file_and_redirect() {
    let text = "### Shared\r\nX-Shared: yes\r\n\r\n###\r\n# @name create_item\r\n# @curl-location\r\n# @jq .items[0]\r\nPOST https://api.example.com/items\r\nContent-Type: text/plain\r\n\r\n< ./payload.json\r\n>>! ./out.txt\r\n";
    let doc = parse_document(text);
    assert_eq!(doc.blocks.len(), 2);
    assert!(doc.blocks[0].is_shared);
    assert!(!doc.blocks[0].is_executable());
    assert_eq!(doc.executable_blocks().len(), 1);

    let b = &doc.blocks[1];
    assert_eq!(b.name.as_deref(), Some("create_item"));
    assert!(b.metadata.contains_key("curl-location"));
    assert_eq!(b.metadata["jq"][0].value, ".items[0]");
    assert_eq!(b.body_file.as_ref().unwrap().path, "./payload.json");
    assert!(!b.body_file.as_ref().unwrap().raw);
    assert_eq!(b.redirect.as_ref().unwrap().file, "./out.txt");
    assert!(b.redirect.as_ref().unwrap().overwrite);
}

#[test]
fn request_index_matches_plugin_semantics() {
    let text = "\
### Shared
User-Agent: nuntio

### Shared heading
# @name same
GET https://example.com/one

### Shared heading
# @name same
GET https://example.com/two

### lookup
GET https://example.com/three

### Other
# @name lookup
GET https://example.com/four

### ExactName
# @name ExactName
GET https://example.com/five
";
    let doc = parse_document(text);
    let idx = RequestIndex::build(&doc);

    // Same block having identical heading and explicit name is unique, not ambiguous.
    assert!(matches!(
        idx.resolve("ExactName"),
        NameResolution::Resolved(_)
    ));
    // Exact case-sensitive match.
    assert!(matches!(
        idx.resolve("exactname"),
        NameResolution::Undefined
    ));
    // Shared block is excluded.
    assert!(matches!(idx.resolve("Shared"), NameResolution::Undefined));

    // Duplicate explicit names & duplicate headings are ambiguous.
    match idx.resolve("same") {
        NameResolution::Ambiguous(cands) => {
            assert_eq!(cands.len(), 2);
            assert_eq!(cands[0].line, 5);
            assert_eq!(cands[1].line, 9);
        }
        other => panic!("expected ambiguous for 'same', got {other:?}"),
    }

    // Heading colliding with explicit name is ambiguous.
    match idx.resolve("lookup") {
        NameResolution::Ambiguous(cands) => {
            assert_eq!(cands.len(), 2);
            assert_eq!(cands[0].line, 12);
            assert_eq!(cands[1].line, 16);
        }
        other => panic!("expected ambiguous for 'lookup', got {other:?}"),
    }

    let path = PathBuf::from("test.http");
    let err = select_request(&doc, &RequestSelector::Name("lookup".into()), &path).unwrap_err();
    assert_eq!(err.exit_code(), exit_code::INVALID_INPUT);
    let msg = err.to_string();
    assert!(msg.contains("12") && msg.contains("16"), "msg: {msg}");

    // Selecting Shared by name or line fails cleanly.
    let shared_err =
        select_request(&doc, &RequestSelector::Name("Shared".into()), &path).unwrap_err();
    assert_eq!(shared_err.exit_code(), exit_code::INVALID_INPUT);
    let shared_line_err = select_request(&doc, &RequestSelector::Line(1), &path).unwrap_err();
    assert_eq!(shared_line_err.exit_code(), exit_code::INVALID_INPUT);

    // Selecting ambiguous block by --line or --index succeeds unambiguously.
    let by_line = select_request(&doc, &RequestSelector::Line(10), &path).unwrap();
    assert_eq!(by_line.url, "https://example.com/two");
    let by_index = select_request(&doc, &RequestSelector::Index(2), &path).unwrap();
    assert_eq!(by_index.url, "https://example.com/two");

    // Positional numeric selector prefers an exact literal name over index, while `#N` forces index.
    let numeric_doc = parse_document(
        "### First\n# @name 2\nGET https://example.com/named-two\n\n### Second\nGET https://example.com/second-req\n",
    );
    assert_eq!(
        select_request(
            &numeric_doc,
            &RequestSelector::Positional("2".into()),
            &path
        )
        .unwrap()
        .url,
        "https://example.com/named-two"
    );
    assert_eq!(
        select_request(
            &numeric_doc,
            &RequestSelector::Positional("#2".into()),
            &path
        )
        .unwrap()
        .url,
        "https://example.com/second-req"
    );
    assert_eq!(
        select_request(&numeric_doc, &RequestSelector::Index(2), &path)
            .unwrap()
            .url,
        "https://example.com/second-req"
    );
}

#[test]
fn env_layering_and_outer_to_inner_precedence() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let sub = root.join("services").join("api");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("nuntio.toml"), "").unwrap(); // marks the top of the project

    // Outer dir files
    fs::write(
        root.join(".env"),
        "FROM_OS_OVERRIDDEN=from_outer_dotenv\nOUTER_ONLY=outer_val\nLAYER=outer_dotenv\nQUOTED=\"hello world\"\n",
    )
    .unwrap();
    fs::write(
        root.join("http-client.env.json"),
        r#"{
  "$kulalaShared": {
    "SHARED_VAR": "outer_kulala_shared",
    "$kulalaDefaultHeaders": {
      "X-Trace": "outer-kulala",
      "X-Only-Outer": "yes"
    }
  },
  "dev": {
    "JSON_VAR": "outer_dev_json",
    "NESTED": { "user": "outer_db_user", "port": 5432 }
  }
}"#,
    )
    .unwrap();

    // Inner dir dotenv files (all 5 in exact precedence order)
    fs::write(sub.join(".env"), "DOT_ORDER=1_env\nLAYER=inner_dotenv\n").unwrap();
    fs::write(sub.join(".env.dev"), "DOT_ORDER=2_env_dev\n").unwrap();
    fs::write(sub.join(".env.local"), "DOT_ORDER=3_env_local\n").unwrap();
    fs::write(sub.join(".env.dev.local"), "DOT_ORDER=4_env_dev_local\n").unwrap();
    fs::write(
        sub.join(".env.private"),
        "DOT_ORDER=5_env_private\nPRIVATE_DOT=ok\n",
    )
    .unwrap();

    // Inner dir JSON files (all 3 in exact precedence order)
    fs::write(
        sub.join("http-client.env.json"),
        r#"{
  "$shared": {
    "JSON_ORDER": "1_shared",
    "SHARED_VAR": "inner_shared",
    "$default_headers": {
      "x-trace": "inner-shared",
      "Accept": "application/json"
    }
  },
  "dev": {
    "JSON_ORDER": "2_env_dev",
    "NESTED": { "user": "inner_db_user" },
    "$default_headers": {
      "X-Env": "dev"
    }
  }
}"#,
    )
    .unwrap();
    fs::write(
        sub.join("http-client.private.env.json"),
        r#"{ "dev": { "JSON_ORDER": "3_private_env", "PRIV_ONE": "p1" } }"#,
    )
    .unwrap();
    fs::write(
        sub.join("http-client.env.private.json"),
        r#"{ "dev": { "JSON_ORDER": "4_env_private", "PRIV_TWO": "p2" } }"#,
    )
    .unwrap();

    let mut os_env = BTreeMap::new();
    os_env.insert("OS_ONLY".into(), "from_os".into());
    os_env.insert("FROM_OS_OVERRIDDEN".into(), "from_os".into());

    let resolved = resolve_env(&sub, "dev", Some(&os_env)).unwrap();

    assert_eq!(resolved.vars["OS_ONLY"], "from_os");
    assert_eq!(resolved.vars["FROM_OS_OVERRIDDEN"], "from_outer_dotenv");
    assert_eq!(resolved.vars["OUTER_ONLY"], "outer_val");
    assert_eq!(resolved.vars["QUOTED"], "hello world");
    assert_eq!(resolved.vars["DOT_ORDER"], "5_env_private");
    assert_eq!(resolved.vars["PRIVATE_DOT"], "ok");
    assert_eq!(resolved.vars["SHARED_VAR"], "inner_shared");
    assert_eq!(resolved.vars["JSON_ORDER"], "4_env_private");
    assert_eq!(resolved.vars["PRIV_ONE"], "p1");
    assert_eq!(resolved.vars["PRIV_TWO"], "p2");
    assert_eq!(resolved.vars["NESTED"]["user"], "inner_db_user");

    // Case-insensitive header merging across outer kulala -> inner shared -> inner profile
    assert_eq!(resolved.header("X-Only-Outer"), Some("yes"));
    assert_eq!(resolved.header("X-Trace"), Some("inner-shared"));
    assert_eq!(resolved.header("Accept"), Some("application/json"));
    assert_eq!(resolved.header("X-Env"), Some("dev"));
}

#[test]
fn resolves_headers_vars_content_type_and_url_spaces() {
    let http_content = "\
@host = http://example.com
@path = {{host}}/search?q=hello world
@overrideMe = from_doc

### Shared
@overrideMe = from_shared
User-Agent: shared-agent
X-Case: from-shared
Accept: text/plain

### Create User
# @name create_user
@overrideMe = from_block
POST {{path}}&v={{overrideMe}}&db={{db.user}}
x-case: from-block
X-{{HDR_KEY}}: val-{{ENV_NUM}}

{
  \"nested\": \"{{db.user}}\",
  \"bool\": {{FLAG}}
}
";
    let doc = parse_document(http_content);
    let path = PathBuf::from("requests.http");
    let block = select_request(&doc, &RequestSelector::Name("create_user".into()), &path).unwrap();

    let mut env = ResolvedEnv::default();
    env.vars
        .insert("db".into(), serde_json::json!({ "user": "alice" }));
    env.vars
        .insert("HDR_KEY".into(), serde_json::json!("Custom"));
    env.vars.insert("ENV_NUM".into(), serde_json::json!(42));
    env.vars.insert("FLAG".into(), serde_json::json!(true));
    env.default_headers.push(nuntio::env::EnvHeader {
        name: "User-Agent".into(),
        value: "env-agent".into(),
        source_file: PathBuf::from("http-client.env.json"),
    });
    env.default_headers.push(nuntio::env::EnvHeader {
        name: "X-From-Env".into(),
        value: "env-val".into(),
        source_file: PathBuf::from("http-client.env.json"),
    });

    let resolved = resolve_request(&doc, block, &env, &path).unwrap();
    assert_eq!(resolved.name.as_deref(), Some("create_user"));
    assert_eq!(resolved.http_method(), Some("POST"));
    assert_eq!(
        resolved.http_url(),
        Some("http://example.com/search?q=hello%20world&v=from_block&db=alice")
    );
    assert_eq!(resolved.header("X-From-Env"), Some("env-val"));
    assert_eq!(resolved.header("User-Agent"), Some("shared-agent"));
    assert_eq!(resolved.header("X-Case"), Some("from-block"));
    assert_eq!(resolved.header("X-Custom"), Some("val-42"));
    assert_eq!(resolved.header("Content-Type"), Some("application/json"));
    let body_str = String::from_utf8(resolved.body).unwrap();
    assert!(body_str.contains("\"nested\": \"alice\""));
    assert!(body_str.contains("\"bool\": true"));
}

#[test]
fn infers_form_urlencoded_and_respects_explicit_content_type() {
    let path = PathBuf::from("form.http");
    let env = ResolvedEnv::default();

    let doc1 = parse_document("POST https://example.com/login\n\nuser=alice&role=admin\n");
    let r1 = resolve_request(&doc1, &doc1.blocks[0], &env, &path).unwrap();
    assert_eq!(
        r1.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );

    let doc2 = parse_document(
        "POST https://example.com/custom\ncontent-type: text/plain\n\n{\"not\": \"overridden\"}\n",
    );
    let r2 = resolve_request(&doc2, &doc2.blocks[0], &env, &path).unwrap();
    assert_eq!(r2.header("Content-Type"), Some("text/plain"));

    let doc3 = parse_document("POST https://example.com/xml\n\n<note>\n  <to>Bob</to>\n</note>\n");
    let r3 = resolve_request(&doc3, &doc3.blocks[0], &env, &path).unwrap();
    assert_eq!(r3.header("Content-Type"), None);
}

#[test]
fn rejects_unsupported_features_and_unresolved_vars_without_leaking_secrets() {
    let path = PathBuf::from("unsupported.http");
    let mut env = ResolvedEnv::default();
    env.vars.insert(
        "SUPER_SECRET".into(),
        serde_json::json!("sk_live_never_echo"),
    );

    let cases: &[(&str, &str)] = &[
        ("GET https://example.com/{{missing_var}}", "missing_var"),
        (
            "GET https://example.com/{{auth.response.body.$.token}}",
            "auth.response.body.$.token",
        ),
        (
            "# @assert unknown_target == 200\nGET https://example.com/ok",
            "# @assert",
        ),
        (
            "# @prompt user Enter username\nGET https://example.com/ok",
            "# @prompt",
        ),
        (
            "# @secret pass Enter password\nGET https://example.com/ok",
            "# @secret",
        ),
        ("# @curl-insecure\nGET https://example.com/ok", "--insecure"),
        ("# @load 10\nGET https://example.com/ok", "# @load"),
        (
            "# @future-unsupported 1\nGET https://example.com/ok",
            "# @future-unsupported",
        ),
        ("GET https://example.com/h3 HTTP/3", "HTTP/3"),
    ];

    for (content, expected_substr) in cases {
        let doc = parse_document(content);
        let block = doc.executable_blocks()[0].1;
        let err = resolve_request(&doc, block, &env, &path).unwrap_err();
        assert_eq!(err.exit_code(), exit_code::INVALID_INPUT, "case: {content}");
        let msg = err.to_string();
        assert!(
            msg.contains("unsupported.http:"),
            "missing file/line in: {msg}"
        );
        assert!(
            msg.contains(expected_substr),
            "expected '{expected_substr}' in '{msg}'"
        );
    }

    // Ensure secret env values are never echoed when header or body fails resolution.
    let secret_body = "POST https://example.com/items\nAuthorization: Bearer {{SUPER_SECRET}}\n\n{\"token\":\"{{SUPER_SECRET}}\",\"bad\":\"{{UNKNOWN_FIELD}}\"}\n";
    let doc = parse_document(secret_body);
    let err = resolve_request(&doc, &doc.blocks[0], &env, &path).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("UNKNOWN_FIELD"), "msg: {msg}");
    assert!(msg.contains("unsupported.http:4"), "msg: {msg}");
    assert!(!msg.contains("sk_live_never_echo"), "leaked secret: {msg}");

    // Ensure invalid header value containing secret does not echo the secret.
    env.vars.insert(
        "BAD_HDR_SECRET".into(),
        serde_json::json!("sk_live_never_echo\r\nInjected: bad"),
    );
    let bad_hdr = "GET https://example.com/items\nAuthorization: Bearer {{BAD_HDR_SECRET}}\n";
    let doc_hdr = parse_document(bad_hdr);
    let err_hdr = resolve_request(&doc_hdr, &doc_hdr.blocks[0], &env, &path).unwrap_err();
    let msg_hdr = err_hdr.to_string();
    assert!(
        !msg_hdr.contains("sk_live_never_echo"),
        "leaked secret: {msg_hdr}"
    );
    assert!(msg_hdr.contains("Authorization"), "msg: {msg_hdr}");
}

#[test]
fn env_files_above_the_project_are_ignored() {
    for marker in [Some(".git"), Some("nuntio.toml"), None] {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path().join("project");
        let requests = project.join("api");
        fs::create_dir_all(&requests).unwrap();
        match marker {
            Some(".git") => fs::create_dir(project.join(".git")).unwrap(),
            Some(file) => fs::write(project.join(file), "").unwrap(),
            None => {}
        }
        fs::write(tmp.path().join(".env"), "ABOVE=leaked\n").unwrap();
        fs::write(
            tmp.path().join("http-client.env.json"),
            r#"{"$shared":{"ABOVE_JSON":"leaked","$default_headers":{"X-Above":"leaked"}}}"#,
        )
        .unwrap();
        fs::write(project.join(".env"), "PROJECT=yes\n").unwrap();
        fs::write(requests.join(".env"), "REQUESTS=yes\n").unwrap();

        let env = resolve_env(&requests, "dev", Some(&BTreeMap::new())).unwrap();

        assert!(env.vars.contains_key("REQUESTS"), "{marker:?}");
        // Without a marker there is no telling where the project starts
        assert_eq!(
            env.vars.contains_key("PROJECT"),
            marker.is_some(),
            "{marker:?}"
        );
        assert!(!env.vars.contains_key("ABOVE"), "{marker:?}");
        assert!(!env.vars.contains_key("ABOVE_JSON"), "{marker:?}");
        assert_eq!(env.header("X-Above"), None, "{marker:?}");
    }
}

#[test]
fn runs_supported_request_from_repo_demo_fixture_while_rejecting_unsupported_ones() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let examples_dir = manifest_dir.parent().unwrap().join("examples");
    let demo_path = examples_dir.join("demo.http");
    let content = fs::read_to_string(&demo_path).unwrap();
    let doc = parse_document(&content);

    // demo.http has many requests including unsupported features; `create_session` is fully supported.
    let env = resolve_env(&examples_dir, "dev", Some(&BTreeMap::new())).unwrap();
    let block = select_request(
        &doc,
        &RequestSelector::Name("create_session".into()),
        &demo_path,
    )
    .unwrap();
    let resolved = resolve_request(&doc, block, &env, &demo_path).unwrap();
    assert_eq!(resolved.http_method(), Some("POST"));
    assert_eq!(resolved.http_url(), Some("https://httpbin.org/post"));
    assert_eq!(resolved.header("User-Agent"), Some("nuntio.nvim/1.0"));
    assert_eq!(resolved.header("X-Demo-Suite"), Some("active"));
    assert_eq!(resolved.header("X-Environment"), Some("dev"));
    assert_eq!(
        resolved.header("Authorization"),
        Some("Bearer dev_secret_token_12345")
    );
    let body_json: serde_json::Value = serde_json::from_slice(&resolved.body).unwrap();
    assert_eq!(body_json["client"], "nuntio.nvim");
    assert_eq!(body_json["environment"], "development");
    assert!(body_json["uuid"].as_str().unwrap().len() == 36);
    assert!(body_json["random_id"].as_u64().unwrap() >= 1000);

    // Selecting chained_request without an executed ChainStore fails cleanly before sending
    // indicating the missing prerequisite request.
    let chained = select_request(
        &doc,
        &RequestSelector::Name("chained_request".into()),
        &demo_path,
    )
    .unwrap();
    let err = resolve_request(&doc, chained, &env, &demo_path).unwrap_err();
    assert!(matches!(err, NuntioError::Resolution { .. }));
    assert!(err.to_string().contains("create_session.response"));
}

#[test]
fn redacts_credentials_and_verifies_dynamic_interpolation() {
    let mut vars = BTreeMap::new();
    vars.insert("x".into(), "ok".into());
    let env = BTreeMap::new();
    let s = interpolate_strict("{{$uuid}} {{x}}", &vars, &env, DEFAULT_MAX_DEPTH).unwrap();
    assert!(s.ends_with(" ok"));
    assert_eq!(
        redact_url("https://admin:pw@host.local/a?token=secret123&safe=1"),
        "https://<redacted>@host.local/a?token=<redacted>&safe=1"
    );
}

#[test]
fn last_shared_block_wins_and_dotenv_parses_edge_cases() {
    let text = "\
@scope = from_doc

### Shared
@scope = from_first_shared
X-Shared: first
X-Only-First: yes

### Shared
@scope = from_second_shared
X-Shared: second

### Target
GET https://example.com/{{scope}}
";
    let doc = parse_document(text);
    let env = ResolvedEnv::default();
    let path = PathBuf::from("multi_shared.http");
    let block = select_request(&doc, &RequestSelector::Name("Target".into()), &path).unwrap();
    let resolved = resolve_request(&doc, block, &env, &path).unwrap();

    // Matches Lua Document.find_shared_block: the last ### Shared block wins.
    assert_eq!(
        resolved.http_url(),
        Some("https://example.com/from_second_shared")
    );
    assert_eq!(resolved.header("X-Shared"), Some("second"));
    assert_eq!(resolved.header("X-Only-First"), None);

    // Dotenv edge cases: embedded '=', single/double quotes, empty values, comments.
    let parsed = nuntio::env::parse_dotenv(
        "# comment\nBASE64=abc==\nSINGLE='hello world'\nDOUBLE=\"foo bar\"\nEMPTY=\nDOTTED.KEY=val\n",
    );
    let map: BTreeMap<String, String> = parsed.into_iter().collect();
    assert_eq!(map["BASE64"], "abc==");
    assert_eq!(map["SINGLE"], "hello world");
    assert_eq!(map["DOUBLE"], "foo bar");
    assert_eq!(map["EMPTY"], "");
    assert_eq!(map["DOTTED.KEY"], "val");
}
