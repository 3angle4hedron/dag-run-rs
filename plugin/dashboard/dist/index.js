/* dag-run dashboard page (/dag-run): binary status, recent runs and CLI usage.
 * Plain IIFE using the Lobotomy web dashboard SDK (React + hooks). Calls the plugin's own
 * backend route under /api/plugins/dag-run/status; binary checks and run records come
 * from the Rust `dag-run` binary and its state dir (~/.lobotomy/state/dag).
 */
(function () {
  var SDK = window.__LOBOTOMY_PLUGIN_SDK__ || window.__HERMES_PLUGIN_SDK__;
  var PLUGINS = window.__LOBOTOMY_PLUGINS__ || window.__HERMES_PLUGINS__;
  if (!SDK || !PLUGINS) return;
  var React = SDK.React;
  var useState = SDK.hooks.useState;
  var useEffect = SDK.hooks.useEffect;
  var useCallback = SDK.hooks.useCallback;
  var h = React.createElement;
  var API = "/api/plugins/dag-run";

  var card = { background: "var(--card, #1a1726)", border: "1px solid var(--border, #302b44)", borderRadius: 10, padding: 14, marginBottom: 12 };
  var btnAlt = { padding: "6px 12px", borderRadius: 7, border: "1px solid var(--border, #4a4366)", background: "transparent", color: "inherit", cursor: "pointer", fontSize: 13 };
  var mono = { fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace", fontSize: 12 };
  var dim = { opacity: 0.7, fontSize: 13 };

  var FALLBACK_USAGE = [
    "dag-run validate --spec spec.json",
    "dag-run define --spec spec.json",
    "dag-run run --spec spec.json --auto-accept"
  ];

  function api(path, opts) {
    return fetch(API + path, opts).then(function (r) {
      return r.json().then(function (body) {
        if (!r.ok) throw new Error(body && body.error ? body.error : "HTTP " + r.status);
        return body;
      });
    });
  }

  function verdictColor(v) {
    if (v === "verified") return "#86efac";
    if (v === "needs_repair") return "#fcd34d";
    if (v === "blocked") return "#fca5a5";
    return "#c4b5fd";
  }

  function day(ts) {
    if (!ts) return "";
    try { return new Date(ts * 1000).toISOString().slice(0, 10); } catch (e) { return ""; }
  }

  function DagRunPage() {
    var _s = useState(null), status = _s[0], setStatus = _s[1];
    var _e = useState(""), err = _e[0], setErr = _e[1];
    var _b = useState(true), busy = _b[0], setBusy = _b[1];

    var refresh = useCallback(function () {
      setBusy(true); setErr("");
      api("/status")
        .then(function (d) { setStatus(d); })
        .catch(function (e) { setErr(String(e.message || e)); })
        .then(function () { setBusy(false); });
    }, []);

    useEffect(function () { refresh(); }, [refresh]);

    var bin = (status && status.binary) || {};
    var found = Boolean(bin.found);
    var runs = (status && status.runs) || [];
    var usage = (status && status.usage && status.usage.length) ? status.usage : FALLBACK_USAGE;

    return h("div", { style: { padding: 18, maxWidth: 1100, margin: "0 auto" } },
      h("div", { style: { display: "flex", alignItems: "center", gap: 12, marginBottom: 6 } },
        h("h1", { style: { fontSize: 22, fontWeight: 600, margin: 0 } }, "DAG Runs"),
        status && status.version ? h("span", { style: dim }, "v" + status.version) : null,
        h("span", { style: { flex: 1 } }),
        h("button", { style: btnAlt, onClick: refresh, disabled: busy }, busy ? "Checking…" : "Refresh")
      ),
      h("div", { style: { ...dim, marginBottom: 14 } }, "A goal as a graph of small nodes: ready nodes run in parallel, write scopes never overlap, failed nodes are repaired and a separate verify node checks the goal."),

      err ? h("div", { style: { ...card, borderColor: "#7f1d1d", color: "#fca5a5" } }, err) : null,

      !status && busy
        ? h("div", { style: card }, h("div", { style: dim }, "Checking dag-run…"))
        : null,

      status ? h("div", { style: { ...card, borderColor: found ? "var(--border, #302b44)" : "#7f1d1d" } },
        h("div", { style: { display: "flex", gap: 10, alignItems: "center", marginBottom: 6 } },
          h("span", { style: { fontWeight: 600 } }, "dag-run binary"),
          h("span", { style: { ...mono, color: found ? "#86efac" : "#fca5a5" } }, found ? "found (" + (bin.source || "?") + ")" : "not found"),
          h("span", { style: { flex: 1 } }),
          found && bin.version ? h("span", { style: mono }, bin.version) : null
        ),
        found ? h("div", { style: { ...mono, opacity: 0.65, wordBreak: "break-all" } }, bin.path || "") : null,
        found && bin.error ? h("div", { style: { ...mono, color: "#fcd34d", marginTop: 4 } }, "version check failed: " + bin.error) : null,
        !found ? h("div", { style: { ...dim, marginTop: 4 } }, status.install_hint || "Install the dag-run binary to use this plugin.") : null
      ) : null,

      status ? h("div", { style: card },
        h("div", { style: { display: "flex", gap: 10, alignItems: "center", marginBottom: 8 } },
          h("span", { style: { fontWeight: 600 } }, "Recent runs"),
          h("span", { style: dim }, runs.length ? runs.length + " in " + status.state_dir : "none in " + status.state_dir)
        ),
        runs.length === 0
          ? h("div", { style: dim }, "No run records yet. Define a run with `dag-run define --spec spec.json`.")
          : runs.slice(0, 5).map(function (r) {
              return h("div", { key: r.run, style: { display: "flex", gap: 10, alignItems: "center", padding: "5px 0", borderBottom: "1px solid rgba(255,255,255,0.06)" } },
                h("span", { style: { ...mono, fontWeight: 600, whiteSpace: "nowrap" } }, r.run),
                h("span", { style: { ...dim, flex: 1, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }, title: r.goal }, r.goal),
                h("span", { style: { ...mono, opacity: 0.65, whiteSpace: "nowrap" } }, r.accepted + "/" + r.nodes + " accepted"),
                r.verdict ? h("span", { style: { ...mono, color: verdictColor(r.verdict), whiteSpace: "nowrap" } }, r.verdict) : null,
                h("span", { style: { ...mono, opacity: 0.5, whiteSpace: "nowrap" } }, day(r.created_at))
              );
            })
      ) : null,

      h("div", { style: card },
        h("div", { style: { fontWeight: 600, marginBottom: 8 } }, "CLI"),
        usage.map(function (line) {
          return h("div", { key: line, style: { ...mono, padding: "3px 0", wordBreak: "break-all" } }, line);
        }),
        h("div", { style: { ...dim, marginTop: 8 } }, "Also available as the `dag_run` tool (action validate|define|status|ready|settle|report|repair|verdict|run), slash /dag-run and `hermes dag-run …`.")
      )
    );
  }

  PLUGINS.register("dag-run", DagRunPage);
})();
