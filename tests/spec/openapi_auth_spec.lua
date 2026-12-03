local Auth = require("nuntio.openapi.auth")
local Cache = require("nuntio.openapi.cache")
local Config = require("nuntio.config")
local Diagnostics = require("nuntio.lsp.diagnostics")
local Fetch = require("nuntio.openapi.fetch")
local OpenApi = require("nuntio.openapi")
local Store = require("nuntio.store")

describe("OpenAPI Auth, Transport Hardening, Trust & Concurrency", function()
  -- Helper to start a threaded local Python HTTP server on a given port
  local py_server_1 = [[
import http.server, json, time, base64, threading
from urllib.parse import urlparse, parse_qs

hits = {}
lock = threading.Lock()

def inc(path):
    with lock:
        hits[path] = hits.get(path, 0) + 1
        return hits[path]

def make_spec(title, path="/items"):
    return json.dumps({
        "openapi": "3.0.3",
        "info": {"title": title, "version": "1.0.0"},
        "paths": {
            path: {
                "get": {
                    "summary": "Get " + title,
                    "responses": {"200": {"description": "OK"}}
                }
            }
        }
    }).encode("utf-8")

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        parsed = urlparse(self.path)
        p = parsed.path

        if p == "/hits":
            qs = parse_qs(parsed.query)
            target = qs.get("path", [""])[0]
            with lock:
                c = hits.get(target, 0)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"hits": c}).encode("utf-8"))
            return

        if p == "/reset-hits":
            with lock:
                hits.clear()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"ok":true}')
            return

        inc(p)

        if p == "/protected-bearer":
            auth = self.headers.get("Authorization", "")
            if auth in ("Bearer super_docs_token_123", "Bearer session_secret_abc"):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(make_spec("Protected Bearer API"))
            else:
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                self.send_header("WWW-Authenticate", 'Bearer realm="docs"')
                self.end_headers()
                self.wfile.write(b'{"error":"unauthorized"}')
            return

        if p == "/check-no-auth":
            auth = self.headers.get("Authorization", "")
            tok = self.headers.get("X-Docs-Token", "")
            title = "AUTH_LEAKED" if (auth or tok) else "Clean No Auth API"
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec(title))
            return

        if p == "/protected-header":
            if self.headers.get("X-Docs-Token") == "Docs hdr_secret_456" and self.headers.get("X-Extra") == "extra_val_789":
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(make_spec("Custom Header API"))
            else:
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"error":"missing header"}')
            return

        if p == "/protected-basic":
            expected = "Basic " + base64.b64encode(b"docsuser:docspass99").decode("ascii")
            if self.headers.get("Authorization") == expected:
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(make_spec("Basic Auth API"))
            else:
                self.send_response(401)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b'{"error":"bad basic"}')
            return

        if p == "/forbidden":
            self.send_response(403)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":"forbidden"}')
            return

        if p == "/server-error":
            self.send_response(500)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            self.wfile.write(b'Internal failure')
            return

        if p == "/sso-login":
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(b'<!DOCTYPE html><html><body><h1>Sign in with SSO</h1></body></html>')
            return

        if p == "/sso-sniff":
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.end_headers()
            self.wfile.write(b'  <!doctype html>\n<html><body>Login required</body></html>')
            return

        if p == "/redir-same-origin":
            self.send_response(302)
            self.send_header("Location", "/protected-bearer")
            self.end_headers()
            return

        if p == "/redir-cross-origin":
            self.send_response(302)
            self.send_header("Location", "http://127.0.0.1:19882/leak-check")
            self.end_headers()
            return

        if p == "/redir-cross-sso":
            self.send_response(302)
            self.send_header("Location", "http://127.0.0.1:19882/sso-page")
            self.end_headers()
            return

        if p == "/redir-loop":
            self.send_response(302)
            self.send_header("Location", "/redir-loop")
            self.end_headers()
            return

        if p.startswith("/redir-hop/"):
            n = int(p.split("/")[-1])
            self.send_response(302)
            self.send_header("Location", "/redir-hop/%d" % (n + 1))
            self.end_headers()
            return

        if p == "/flaky-401":
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":"auth required"}')
            return

        if p == "/slow-spec":
            time.sleep(0.18)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec("Deduplicated Slow API"))
            return

        if p == "/very-slow":
            time.sleep(2.0)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec("Should Be Cancelled"))
            return

        if p == "/slow-a":
            time.sleep(0.30)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec("Slow Spec A"))
            return

        if p == "/fast-b":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec("Fast Spec B"))
            return

        if p == "/trust-check":
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec("Trusted Remote API"))
            return

        self.send_response(404)
        self.end_headers()

    def log_message(self, format, *args):
        pass

class ThreadedServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True

ThreadedServer(("127.0.0.1", 19881), Handler).serve_forever()
]]

  local py_server_2 = [[
import http.server, json

def make_spec(title):
    return json.dumps({
        "openapi": "3.0.3",
        "info": {"title": title, "version": "1.0.0"},
        "paths": {"/ping": {"get": {"summary": "Ping", "responses": {"200": {"description": "OK"}}}}}
    }).encode("utf-8")

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/leak-check":
            auth = self.headers.get("Authorization")
            docs = self.headers.get("X-Docs-Token")
            title = "LEAKED_CROSS_ORIGIN" if (auth or docs) else "Cross Origin Safe"
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(make_spec(title))
            return

        if self.path == "/sso-page":
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.end_headers()
            self.wfile.write(b'<html><body>SSO Login</body></html>')
            return

        if self.path == "/origin-scoped":
            if self.headers.get("Authorization") == "Bearer origin_tok_888":
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(make_spec("Origin Scoped API"))
            else:
                self.send_response(401)
                self.end_headers()
            return

        self.send_response(404)
        self.end_headers()

    def log_message(self, format, *args):
        pass

class ThreadedServer(http.server.ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True

ThreadedServer(("127.0.0.1", 19882), Handler).serve_forever()
]]

  local srv1 = vim.system({ "python3", "-c", py_server_1 })
  local srv2 = vim.system({ "python3", "-c", py_server_2 })

  local function wait_port(port)
    for _ = 1, 40 do
      local conn = vim.uv.new_tcp()
      local ready = false
      conn:connect("127.0.0.1", port, function(err)
        if not err then ready = true end
        conn:close()
      end)
      vim.wait(60, function() return ready end, 10)
      if ready then return true end
    end
    return false
  end

  local ok1 = wait_port(19881)
  local ok2 = wait_port(19882)
  assert_true(ok1 and ok2, "both local OpenAPI test HTTP servers started")

  local function get_hits(path)
    local out = vim.system({ "curl", "-q", "-sS", "http://127.0.0.1:19881/hits?path=" .. path }, { text = true }):wait()
    local decoded = vim.json.decode(out.stdout or "{}")
    return decoded.hits or 0
  end

  local function reset_hits()
    vim.system({ "curl", "-q", "-sS", "http://127.0.0.1:19881/reset-hits" }, { text = true }):wait()
  end

  local function cleanup()
    OpenApi.clear()
    Config.setup({})
    vim.env.NUNTIO_TEST_DOCS_BEARER = nil
    vim.env.NUNTIO_TEST_DOCS_KEY = nil
    vim.env.NUNTIO_TEST_EXTRA_HDR = nil
    vim.env.NUNTIO_TEST_BASIC_U = nil
    vim.env.NUNTIO_TEST_BASIC_P = nil
    vim.env.NUNTIO_TEST_ORIGIN_TOK = nil
    vim.env.NUNTIO_TEST_BAD_SECRET = nil
    Store.globals = {}
  end

  it("enforces curl -q first arg, stdin -K escaping, HTTPS default, CR/LF/NUL rejection, and strict vim.env isolation", function()
    cleanup()

    -- 1. curl argv starts with -q and contains NO URL or credentials
    local args = Fetch.build_curl_args("curl")
    assert_eq(args[1], "curl")
    assert_eq(args[2], "-q", "-q must be the first curl flag to ignore ~/.curlrc")
    assert_eq(args[4], "-K")
    assert_eq(args[5], "-")
    assert_eq(#args, 5)

    -- 2. curl -K config safely escapes quotes/backslashes/tabs and restricts protocols
    local cfg_str, cfg_err = Fetch.build_curl_config("https://api.example.com/openapi.json", {
      { name = "Authorization", value = 'Bearer a"b\\c\td' },
    })
    assert_nil(cfg_err)
    assert_true(cfg_str:find('proto = "=http,https"', 1, true) ~= nil, "restricts curl protocols")
    assert_true(cfg_str:find('header = "Authorization: Bearer a\\"b\\\\c\\td"', 1, true) ~= nil, "escapes quotes, backslashes, tabs")
    assert_true(cfg_str:find('url = "https://api.example.com/openapi.json"', 1, true) ~= nil)

    -- 3. CR/LF/NUL injection in secret values is rejected
    local bad_cfg, bad_err = Fetch.build_curl_config("https://api.example.com/openapi.json", {
      { name = "X-Docs-Token", value = "ok\nurl = file:///etc/passwd" },
    })
    assert_nil(bad_cfg)
    assert_true(bad_err:find("CR/LF/NUL", 1, true) ~= nil)

    local ok_nul, nul_err = Auth.validate_secret_value("abc\0def", "token")
    assert_eq(ok_nul, false)
    assert_true(nul_err:find("CR/LF/NUL", 1, true) ~= nil)

    -- 4. Rejects embedded user:pass@ and non-http(s) URLs
    local p1, e1 = Auth.parse_url("https://user:pass@api.example.com/openapi.json")
    assert_nil(p1)
    assert_true(e1:find("embedded credentials", 1, true) ~= nil)

    local p2, e2 = Auth.parse_url("file:///etc/passwd")
    assert_nil(p2)
    assert_true(e2:find("unsupported protocol", 1, true) ~= nil)

    -- 5. Refuses sending credentials over plain http:// by default
    vim.env.NUNTIO_TEST_DOCS_BEARER = "secret_https_only"
    Config.setup({
      openapi = {
        sources = {
          ["http://127.0.0.1:19881/protected-bearer"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
          },
        },
      },
    })
    local res_http, err_http = Auth.resolve_headers("http://127.0.0.1:19881/protected-bearer")
    assert_nil(res_http)
    assert_eq(err_http.kind, "insecure_http")
    assert_true(not err_http.message:find("secret_https_only", 1, true), "never leaks secret in error")

    -- 6. Strictly reads from vim.env — NEVER from Store.globals
    vim.env.NUNTIO_TEST_DOCS_BEARER = nil
    Store.globals = { NUNTIO_TEST_DOCS_BEARER = "leaked_from_api_globals" }
    Config.setup({
      openapi = {
        sources = {
          ["https://api.example.com/openapi.json"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
          },
        },
      },
    })
    local res_env, err_env = Auth.resolve_headers("https://api.example.com/openapi.json")
    assert_nil(res_env)
    assert_eq(err_env.kind, "missing_env")
    assert_eq(err_env.missing_env, "NUNTIO_TEST_DOCS_BEARER")

    -- 7. Redirect resolver blocks HTTPS->HTTP downgrade & file://, handles relative paths cleanly
    local r_down, e_down = Fetch.resolve_redirect_url("https://api.example.com/openapi.json", "http://api.example.com/openapi.json")
    assert_nil(r_down)
    assert_eq(e_down.kind, "insecure_redirect")

    local r_file, e_file = Fetch.resolve_redirect_url("https://api.example.com/openapi.json", "file:///etc/passwd")
    assert_nil(r_file)
    assert_eq(e_file.kind, "invalid_redirect")

    local r_rel, e_rel = Fetch.resolve_redirect_url("https://api.example.com/docs/", "v2/openapi.json")
    assert_nil(e_rel)
    assert_eq(r_rel, "https://api.example.com/docs/v2/openapi.json")

    -- 8. HTTP response parser skips interim 100 Continue & proxy CONNECT headers
    local parsed_100, p100_err = Fetch.parse_http_response(
      "HTTP/1.1 100 Continue\r\n\r\nHTTP/2 200\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}"
    )
    assert_nil(p100_err)
    assert_eq(parsed_100.status, 200)
    assert_eq(parsed_100.protocol, "HTTP/2")
    assert_eq(parsed_100.headers["content-type"], "application/json")
    assert_eq(parsed_100.body, '{"ok":true}')

    -- 9. Secret redaction in error text
    local red = Fetch.sanitize_error_text(
      "failed token=my_secret_val https://api.example.com/spec?api_key=abc123",
      { "my_secret_val" }
    )
    assert_true(not red:find("my_secret_val", 1, true))
    assert_true(not red:find("abc123", 1, true))

    cleanup()
  end)

  it("classifies HTTP 401, 403, 500, and 200 OK HTML SSO login pages before spec parsing", function()
    cleanup()

    local function fetch_sync(url)
      local done, sp, msg, obj = false, nil, nil, nil
      OpenApi.load_url(url, function(s, m, o)
        done, sp, msg, obj = true, s, m, o
      end, { force = true, trust = true })
      vim.wait(3000, function() return done end, 20)
      assert_true(done, "fetch completed for " .. url)
      return sp, msg, obj
    end

    local sp401, msg401, err401 = fetch_sync("http://127.0.0.1:19881/protected-bearer")
    assert_nil(sp401)
    assert_eq(err401.kind, "auth")
    assert_eq(err401.status, 401)
    assert_true(msg401:find("401", 1, true) ~= nil and msg401:find("openapi auth", 1, true) ~= nil)

    local sp403, _, err403 = fetch_sync("http://127.0.0.1:19881/forbidden")
    assert_nil(sp403)
    assert_eq(err403.kind, "auth")
    assert_eq(err403.status, 403)

    local sp500, _, err500 = fetch_sync("http://127.0.0.1:19881/server-error")
    assert_nil(sp500)
    assert_eq(err500.kind, "http")
    assert_eq(err500.status, 500)

    local spsso, msgsso, errsso = fetch_sync("http://127.0.0.1:19881/sso-login")
    assert_nil(spsso)
    assert_eq(errsso.kind, "sso_html")
    assert_true(msgsso:find("SSO", 1, true) ~= nil)

    local spsniff, _, errsniff = fetch_sync("http://127.0.0.1:19881/sso-sniff")
    assert_nil(spsniff)
    assert_eq(errsniff.kind, "sso_html")

    cleanup()
  end)

  it("supports URL-scoped and origin-scoped bearer, custom header, basic, and headers map auth without leaking across sibling paths", function()
    cleanup()
    vim.env.NUNTIO_TEST_DOCS_BEARER = "super_docs_token_123"
    vim.env.NUNTIO_TEST_DOCS_KEY = "hdr_secret_456"
    vim.env.NUNTIO_TEST_EXTRA_HDR = "extra_val_789"
    vim.env.NUNTIO_TEST_BASIC_U = "docsuser"
    vim.env.NUNTIO_TEST_BASIC_P = "docspass99"
    vim.env.NUNTIO_TEST_ORIGIN_TOK = "origin_tok_888"

    Config.setup({
      openapi = {
        allow_insecure_http = true,
        sources = {
          ["http://127.0.0.1:19881/protected-bearer"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
          },
          ["http://127.0.0.1:19881/protected-header"] = {
            auth = { type = "header", name = "X-Docs-Token", prefix = "Docs ", env = "NUNTIO_TEST_DOCS_KEY" },
            headers = {
              ["X-Extra"] = { env = "NUNTIO_TEST_EXTRA_HDR" },
            },
          },
          ["http://127.0.0.1:19881/protected-basic"] = {
            auth = { type = "basic", user_env = "NUNTIO_TEST_BASIC_U", pass_env = "NUNTIO_TEST_BASIC_P" },
          },
          ["http://127.0.0.1:19882"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_ORIGIN_TOK" },
          },
        },
      },
    })

    local function must_load(url, expected_title)
      local done, sp, err = false, nil, nil
      OpenApi.load_url(url, function(s, e)
        done, sp, err = true, s, e
      end, { force = true, trust = true })
      vim.wait(3000, function() return done end, 20)
      assert_true(done, "loaded " .. url)
      assert_nil(err, "no error for " .. url .. ": " .. tostring(err))
      assert_eq(sp.title, expected_title)
    end

    must_load("http://127.0.0.1:19881/protected-bearer", "Protected Bearer API")
    -- Sibling path on port 19881 MUST NOT receive exact-URL credentials!
    must_load("http://127.0.0.1:19881/check-no-auth", "Clean No Auth API")
    must_load("http://127.0.0.1:19881/protected-header", "Custom Header API")
    must_load("http://127.0.0.1:19881/protected-basic", "Basic Auth API")
    -- Origin-scoped rule on port 19882 applies to /origin-scoped
    must_load("http://127.0.0.1:19882/origin-scoped", "Origin Scoped API")

    -- Status description never exposes secret values
    local desc = Auth.describe_status("http://127.0.0.1:19881/protected-bearer")
    assert_true(desc:find("$NUNTIO_TEST_DOCS_BEARER", 1, true) ~= nil)
    assert_true(not desc:find("super_docs_token_123", 1, true))

    cleanup()
  end)

  it("forwards auth on same-origin redirects, strips auth on cross-origin redirects, and blocks redirect loops/limits", function()
    cleanup()
    vim.env.NUNTIO_TEST_DOCS_BEARER = "super_docs_token_123"
    vim.env.NUNTIO_TEST_DOCS_KEY = "hdr_secret_456"

    Config.setup({
      openapi = {
        allow_insecure_http = true,
        sources = {
          ["http://127.0.0.1:19881/redir-same-origin"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
          },
          ["http://127.0.0.1:19881/redir-cross-origin"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
            headers = { ["X-Docs-Token"] = { env = "NUNTIO_TEST_DOCS_KEY" } },
          },
          ["http://127.0.0.1:19881/redir-cross-sso"] = {
            auth = { type = "bearer", env = "NUNTIO_TEST_DOCS_BEARER" },
          },
        },
      },
    })

    local function fetch_sync(url)
      local done, sp, msg, obj = false, nil, nil, nil
      OpenApi.load_url(url, function(s, m, o)
        done, sp, msg, obj = true, s, m, o
      end, { force = true, trust = true })
      vim.wait(3000, function() return done end, 20)
      assert_true(done, "finished " .. url)
      return sp, msg, obj
    end

    -- Same-origin redirect keeps auth
    local sp_same, err_same = fetch_sync("http://127.0.0.1:19881/redir-same-origin")
    assert_nil(err_same)
    assert_eq(sp_same.title, "Protected Bearer API")

    -- Cross-origin redirect strips Authorization AND custom X-Docs-Token
    local sp_cross, err_cross = fetch_sync("http://127.0.0.1:19881/redir-cross-origin")
    assert_nil(err_cross)
    assert_eq(sp_cross.title, "Cross Origin Safe", "auth headers must NEVER be forwarded cross-origin")

    -- Cross-origin redirect to SSO HTML page reports sso_html with redirect origin
    local sp_sso, msg_sso, obj_sso = fetch_sync("http://127.0.0.1:19881/redir-cross-sso")
    assert_nil(sp_sso)
    assert_eq(obj_sso.kind, "sso_html")
    assert_true(msg_sso:find("127.0.0.1:19882", 1, true) ~= nil)

    -- Redirect loop detected
    local sp_loop, _, obj_loop = fetch_sync("http://127.0.0.1:19881/redir-loop")
    assert_nil(sp_loop)
    assert_eq(obj_loop.kind, "redirect_loop")

    -- Redirect hop limit enforced
    local sp_lim, _, obj_lim = fetch_sync("http://127.0.0.1:19881/redir-hop/1")
    assert_nil(sp_lim)
    assert_eq(obj_lim.kind, "redirect_limit")

    cleanup()
  end)

  it("supports in-memory session auth isolated from Store.globals and wipes it on OpenApi.clear()", function()
    cleanup()
    local url = "http://127.0.0.1:19881/protected-bearer"

    local ok_set, set_err = Auth.set_session_auth(url, {
      type = "bearer",
      _secret = "session_secret_abc",
    }, { allow_insecure_http = true })
    assert_true(ok_set, tostring(set_err))
    assert_true(Auth.has_session_auth(url))
    assert_nil(Store.globals.NUNTIO_TEST_DOCS_BEARER)
    assert_true(vim.tbl_isempty(Store.globals), "session auth must not pollute Store.globals")

    local status_str = Auth.describe_status(url)
    assert_true(status_str:find("in-memory session", 1, true) ~= nil)
    assert_true(not status_str:find("session_secret_abc", 1, true))

    local done, sp, err = false, nil, nil
    OpenApi.load_url(url, function(s, e)
      done, sp, err = true, s, e
    end, { force = true, trust = true })
    vim.wait(3000, function() return done end, 20)
    assert_true(done)
    assert_nil(err)
    assert_eq(sp.title, "Protected Bearer API")

    -- OpenApi.clear() wipes session auth completely
    OpenApi.clear()
    assert_eq(Auth.has_session_auth(url), false)

    local done2, sp2, _, err_obj2 = false, nil, nil, nil
    OpenApi.load_url(url, function(s, m, o)
      done2, sp2, err_obj2 = true, s, o
    end, { force = true, trust = true })
    vim.wait(3000, function() return done2 end, 20)
    assert_true(done2)
    assert_nil(sp2)
    assert_eq(err_obj2.kind, "auth")

    cleanup()
  end)

  it("caches failed fetches to stop LSP retry storms and surfaces diagnostics on # @openapi", function()
    cleanup()
    reset_hits()

    local url = "http://127.0.0.1:19881/flaky-401"
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_option_value("filetype", "http", { buf = buf })
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "# @openapi " .. url,
      "GET http://127.0.0.1:19881/items",
    })

    -- First passive check triggers 1 background fetch
    Diagnostics.check(buf)
    vim.wait(3000, function() return OpenApi.get_error_for_url(url) ~= nil end, 20)
    assert_not_nil(OpenApi.get_error_for_url(url))
    assert_eq(OpenApi.get_error_for_url(url).kind, "auth")
    assert_eq(get_hits("/flaky-401"), 1)

    -- Repeated passive LSP calls MUST NOT re-fetch!
    for _ = 1, 5 do
      local sp, msg, meta = OpenApi.get_for_buffer(buf)
      assert_nil(sp)
      assert_eq(meta.kind, "auth")
      assert_true(msg:find("401", 1, true) ~= nil)
      Diagnostics.check(buf)
    end
    vim.wait(120, function() return false end, 20)
    assert_eq(get_hits("/flaky-401"), 1, "failed-fetch cache stopped LSP retry storm")

    -- Diagnostic WARN is shown on the `# @openapi` line
    local diags = vim.diagnostic.get(buf)
    local found_auth_diag = false
    for _, d in ipairs(diags) do
      if d.lnum == 0 and d.severity == vim.diagnostic.severity.WARN and d.message:find("401", 1, true) then
        found_auth_diag = true
      end
    end
    assert_true(found_auth_diag, "surfaces 401 auth diagnostic on # @openapi line")

    -- Explicit force reload retries once
    local done_retry = false
    OpenApi.load_url(url, function() done_retry = true end, { force = true })
    vim.wait(3000, function() return done_retry end, 20)
    assert_true(done_retry)
    assert_eq(get_hits("/flaky-401"), 2, "explicit reload retries fetch")

    pcall(vim.api.nvim_buf_delete, buf, { force = true })
    cleanup()
  end)

  it("deduplicates concurrent load_url calls into 1 HTTP request and invokes ALL queued callbacks", function()
    cleanup()
    reset_hits()
    local url = "http://127.0.0.1:19881/slow-spec"

    local c1_done, c1_title = false, nil
    local c2_done, c2_title = false, nil
    local c3_done, c3_title = false, nil

    OpenApi.load_url(url, function(sp) c1_done = true; c1_title = sp and sp.title end, { trust = true })
    OpenApi.load_url(url, function(sp) c2_done = true; c2_title = sp and sp.title end, { trust = true })
    OpenApi.load_url(url, function(sp) c3_done = true; c3_title = sp and sp.title end, { trust = true })

    vim.wait(3000, function() return c1_done and c2_done and c3_done end, 20)
    assert_true(c1_done and c2_done and c3_done, "all 3 queued callbacks fired")
    assert_eq(c1_title, "Deduplicated Slow API")
    assert_eq(c2_title, "Deduplicated Slow API")
    assert_eq(c3_title, "Deduplicated Slow API")
    assert_eq(get_hits("/slow-spec"), 1, "only 1 HTTP request was issued for 3 concurrent callers")

    cleanup()
  end)

  it("cancels active in-flight fetch on OpenApi.clear() so stale responses never repopulate cache", function()
    cleanup()
    local url = "http://127.0.0.1:19881/very-slow"
    local called = false

    OpenApi.load_url(url, function() called = true end, { trust = true })
    assert_true(OpenApi.is_in_flight(url), "slow fetch is in flight")

    vim.wait(60, function() return false end, 10)
    OpenApi.clear()
    assert_eq(OpenApi.is_in_flight(url), false, "in-flight cleared immediately")

    vim.wait(350, function() return called end, 20)
    assert_eq(called, false, "cancelled fetch callback did not fire")
    assert_nil(Cache.get_url_spec(url), "stale response never repopulated url_cache")
    assert_nil(Cache.get_url_error(url), "cancelled fetch did not populate url_errors")

    cleanup()
  end)

  it("prevents stale manual spec A from overwriting newer manual spec B (race-free manual_seq)", function()
    cleanup()
    local url_a = "http://127.0.0.1:19881/slow-a"
    local url_b = "http://127.0.0.1:19881/fast-b"

    local a_done, b_done = false, false
    OpenApi.load(url_a, function() a_done = true end, { force = true })
    OpenApi.load(url_b, function() b_done = true end, { force = true })

    vim.wait(3000, function() return a_done and b_done end, 20)
    assert_true(a_done and b_done, "both manual loads completed")
    assert_not_nil(OpenApi.manual_spec)
    assert_eq(OpenApi.manual_spec.title, "Fast Spec B", "newer spec B must win even after slower spec A finishes")
    assert_eq(OpenApi.manual_source, url_b)

    cleanup()
  end)

  it("blocks untrusted remote # @openapi background fetches until explicitly trusted and completes auth/trust subcommands", function()
    cleanup()
    reset_hits()
    Config.setup({
      openapi = {
        trust_localhost = false,
        auto_fetch_remote = false,
      },
    })

    local url = "http://127.0.0.1:19881/trust-check"
    local buf = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_option_value("filetype", "http", { buf = buf })
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, {
      "# @openapi " .. url,
      "GET http://127.0.0.1:19881/items",
    })

    -- Passive buffer check MUST NOT fetch untrusted URL
    local sp, _, meta = OpenApi.get_for_buffer(buf)
    assert_nil(sp)
    assert_eq(meta.kind, "untrusted")
    Diagnostics.check(buf)
    vim.wait(120, function() return false end, 20)
    assert_eq(get_hits("/trust-check"), 0, "untrusted remote # @openapi must never auto-fetch in background")

    -- HINT diagnostic is emitted on `# @openapi` line
    local diags = vim.diagnostic.get(buf)
    local has_hint = false
    for _, d in ipairs(diags) do
      if d.lnum == 0 and d.severity == vim.diagnostic.severity.HINT and d.message:find("trust", 1, true) then
        has_hint = true
      end
    end
    assert_true(has_hint, "untrusted directive emits HINT diagnostic")

    -- Explicit trust unlocks background fetch
    OpenApi.trust_url(url)
    assert_true(OpenApi.is_trusted(url))
    OpenApi.get_for_buffer(buf)
    vim.wait(3000, function() return Cache.get_url_spec(url) ~= nil end, 20)
    assert_not_nil(Cache.get_url_spec(url))
    assert_eq(Cache.get_url_spec(url).title, "Trusted Remote API")
    assert_eq(get_hits("/trust-check"), 1)

    -- Command completions include `auth` and `trust`
    vim.g.loaded_nuntio = nil
    dofile("plugin/nuntio.lua")
    local oa_subs = vim.fn.getcompletion("Nuntio openapi ", "cmdline")
    assert_true(vim.tbl_contains(oa_subs, "auth"), "openapi auth completable")
    assert_true(vim.tbl_contains(oa_subs, "trust"), "openapi trust completable")
    assert_true(vim.tbl_contains(oa_subs, "status"), "openapi status completable")
    assert_true(vim.tbl_contains(oa_subs, "reload"), "openapi reload completable")
    assert_true(vim.tbl_contains(oa_subs, "clear"), "openapi clear completable")

    -- Verify `:Nuntio endpoints` surfaces cached 401 auth errors directly instead of prompting for a new URL
    local Endpoints = require("nuntio.ui.endpoints")
    local url_401 = "http://127.0.0.1:19881/flaky-401"
    local done_401 = false
    OpenApi.load_url(url_401, function() done_401 = true end, { force = true, trust = true })
    vim.wait(3000, function() return done_401 end, 20)
    assert_true(done_401)

    local buf_401 = vim.api.nvim_create_buf(false, true)
    vim.api.nvim_set_option_value("filetype", "http", { buf = buf_401 })
    vim.api.nvim_buf_set_lines(buf_401, 0, -1, false, {
      "# @openapi " .. url_401,
      "GET http://127.0.0.1:19881/items",
    })
    vim.api.nvim_set_current_buf(buf_401)

    local orig_input, orig_notify = vim.ui.input, vim.notify
    local prompted_input = false
    local last_notice = nil
    vim.ui.input = function() prompted_input = true end
    vim.notify = function(msg) last_notice = tostring(msg) end
    local ok_ep, ep_err = pcall(Endpoints.open)
    vim.ui.input, vim.notify = orig_input, orig_notify
    assert_true(ok_ep, tostring(ep_err))
    assert_eq(prompted_input, false, "must NOT fall through to URL prompt on cached 401 auth error")
    assert_not_nil(last_notice)
    assert_true(last_notice:find("401", 1, true) ~= nil, "notifies actionable 401 auth message: " .. tostring(last_notice))

    pcall(vim.api.nvim_buf_delete, buf_401, { force = true })
    pcall(vim.api.nvim_buf_delete, buf, { force = true })
    cleanup()
  end)

  pcall(function() srv1:kill("sigterm") end)
  pcall(function() srv2:kill("sigterm") end)
end)
