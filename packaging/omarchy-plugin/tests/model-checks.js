.pragma library

// Checks of the widget's pure logic (Model.js), run by harness.qml. `run` returns the failures,
// one sentence each; none means every check held. `realLine` is the first line the real
// `pdrive status --json --follow` printed with no daemon running (see
// crates/pdrive/tests/omarchy_plugin.rs).

function run(Model, realLine) {
  var failures = []
  function check(condition, what) {
    if (!condition) failures.push(what)
  }
  function same(actual, expected, what) {
    var a = JSON.stringify(actual)
    var e = JSON.stringify(expected)
    if (a !== e) failures.push(what + ": expected " + e + ", got " + a)
  }
  // Characters (code points), counted apart from Model.js: the engine's Array.from counts
  // UTF-16 code units.
  function points(text) {
    var count = 0
    for (var i = 0; i < text.length; i++) {
      var code = text.charCodeAt(i)
      if (code >= 0xD800 && code <= 0xDBFF) i++
      count++
    }
    return count
  }
  function line(fields) {
    var value = {
      state: "up_to_date", text: "Up to date", reason: null, syncing: 0, held_deletions: 0,
      problems: [], local_root: "/home/alice/ProtonDrive", in_progress: []
    }
    for (var key in fields) value[key] = fields[key]
    return JSON.stringify(value)
  }

  // --- parse: what pdrive prints is accepted, anything else is rejected ---------------------
  var parsed = Model.parse(line({
    state: "incomplete", text: "Synced, except 2 problems", syncing: 3, held_deletions: 1,
    problems: [{ path: "a.txt", problem: "a.txt: unsyncable (why)" }, { path: null, problem: "run" }],
    in_progress: ["docs/b.txt"], extra: "ignored"
  }))
  check(parsed !== null, "a status line is parsed")
  if (parsed !== null) {
    same(parsed.state, "incomplete", "state")
    same(parsed.text, "Synced, except 2 problems", "text")
    same(parsed.reason, "", "no reason is an empty reason")
    same(parsed.syncing, 3, "syncing")
    same(parsed.heldDeletions, 1, "held deletions")
    same(parsed.problems, ["a.txt: unsyncable (why)", "run"], "problems")
    same(parsed.problemCount, 2, "problem count")
    same(parsed.inProgress, ["docs/b.txt"], "files in progress")
    same(parsed.localRoot, "/home/alice/ProtonDrive", "local root")
  }
  var rejected = [
    ["", "an empty line"],
    ["not json <b>bold</b>", "a line that is not JSON"],
    ["[1, 2]", "an array"],
    ["null", "null"],
    ["\"up_to_date\"", "a bare string"],
    [line({ state: "bogus" }), "an unknown state"],
    [line({ state: "<b>error</b>" }), "a state with markup"],
    [line({ text: 3 }), "a headline that is not text"],
    [line({ reason: { html: "<b>" } }), "a reason that is not text"],
    [line({ syncing: -1 }), "a negative count"],
    [line({ syncing: 1.5 }), "a fractional count"],
    [line({ syncing: "3" }), "a count that is text"],
    [line({ held_deletions: null }), "a missing count"],
    [line({ problems: "a.txt" }), "problems that are not a list"],
    [line({ problems: ["a.txt"] }), "a problem that is not an object"],
    [line({ problems: [{ problem: 3 }] }), "a problem that is not text"],
    [line({ in_progress: [3] }), "a file in progress that is not text"],
    [line({ in_progress: null }), "no list of files in progress"],
    [line({ local_root: 7 }), "a local root that is not text"]
  ]
  for (var r = 0; r < rejected.length; r++)
    same(Model.parse(rejected[r][0]), null, "rejected: " + rejected[r][1])
  var huge = line({ text: new Array(Model.MAX_LINE + 2).join("x") })
  same(Model.parse(huge), null, "rejected: a line longer than MAX_LINE")

  // Only an absolute local root is ever opened.
  same(Model.parse(line({ local_root: "--help" })).localRoot, "", "a local root read as an option")
  same(Model.parse(line({ local_root: "relative/dir" })).localRoot, "", "a relative local root")
  same(Model.parse(line({ local_root: null })).localRoot, "", "no local root")

  // Lists are cut to MAX_ROWS, with their length kept.
  var many = []
  for (var p = 0; p < 25; p++) many.push({ path: "f" + p, problem: "f" + p + ": unsyncable" })
  var cut = Model.parse(line({ state: "incomplete", problems: many }))
  same(cut.problems.length, Model.MAX_ROWS, "problems are cut to MAX_ROWS")
  same(cut.problemCount, 25, "the number of problems is kept")
  var files = []
  for (var f = 0; f < 40; f++) files.push("dir/file " + f)
  same(Model.parse(line({ state: "syncing", syncing: 40, in_progress: files })).inProgress.length,
       Model.MAX_ROWS, "files in progress are cut to MAX_ROWS")

  // --- plain: one bounded line, markup shown as it is ---------------------------------------
  same(Model.plain("<b>R&D</b> <img src=x>"), "<b>R&D</b> <img src=x>", "markup is kept as text, never interpreted")
  same(Model.plain("two\nlines\r\tand a tab"), "two lines and a tab", "line breaks become spaces")
  same(Model.plain("a\u0000b\u001bc\u007fd\u0085e"), "abcde", "control characters are dropped")
  same(Model.plain("‮txt.exe‬ ⁦x⁩‏"), "txt.exe x", "bidirectional overrides are dropped")
  var long = Model.plain(new Array(1001).join("é"))
  same(points(long), Model.MAX_TEXT, "a long text is cut to MAX_TEXT characters")
  same(long.charAt(long.length - 1), "…", "a cut text ends with an ellipsis")
  var emoji = Model.plain(new Array(300).join("📁"), 10)
  same(points(emoji), 10, "a cut never splits a character")
  same(emoji, new Array(10).join("📁") + "…", "nine whole characters, then the ellipsis")
  same(Model.plain("a" + new Array(300).join("📁"), 10), "a" + new Array(9).join("📁") + "…",
       "a cut after an odd number of code units keeps whole characters")
  same(Model.plain(null), "", "null is empty")
  same(Model.plain(undefined), "", "undefined is empty")
  var bounded = Model.parse(line({ text: new Array(5000).join("y"), problems: [{ problem: new Array(5000).join("z") }] }))
  same(points(bounded.text), Model.MAX_TEXT, "a long headline is bounded")
  same(points(bounded.problems[0]), Model.MAX_TEXT, "a long problem is bounded")

  // --- states: icon, tone, headline --------------------------------------------------------
  var table = [
    ["not_running", "stopped", "dim", "status.notRunning", -1],
    ["starting", "syncing", "normal", "status.starting", -1],
    ["up_to_date", "up_to_date", "normal", "status.upToDate", -1],
    ["syncing", "syncing", "normal", "status.syncing", 4],
    ["paused", "paused", "dim", "status.paused", -1],
    ["offline", "offline", "dim", "status.offline", -1],
    ["waiting", "attention", "urgent", "status.waiting", 7],
    ["incomplete", "attention", "urgent", "status.incomplete", 2],
    ["attention", "attention", "urgent", "status.attention", -1],
    ["error", "error", "urgent", "status.error", -1]
  ]
  same(table.length, Model.STATES.length, "every state of pdrive is in the table")
  for (var s = 0; s < table.length; s++) {
    var row = table[s]
    var status = Model.parse(line({
      state: row[0], syncing: 4, held_deletions: 7,
      problems: [{ problem: "a" }, { problem: "b" }]
    }))
    check(status !== null, row[0] + " is parsed")
    if (status === null) continue
    same(Model.icon(status), row[1], row[0] + ": icon")
    same(Model.tone(Model.icon(status)), row[2], row[0] + ": tone")
    same(Model.headline(status, false), { key: row[3], count: row[4] }, row[0] + ": headline")
  }
  same(Model.icon(null), "stopped", "no status: stopped")
  same(Model.headline(null, false), { key: "status.connecting", count: -1 }, "no status yet: connecting")
  same(Model.headline(null, true), { key: "status.missing", count: -1 }, "pdrive missing")

  var icons = ["up_to_date", "syncing", "paused", "offline", "attention", "error", "stopped"]
  var glyphs = icons.map(Model.glyph)
  for (var g = 0; g < glyphs.length; g++) {
    var code = glyphs[g].codePointAt(0)
    check(points(glyphs[g]) === 1 && code >= 0xF0000 && code <= 0xFFFFD,
          icons[g] + ": one glyph of the bar's icon font")
    same(glyphs.indexOf(glyphs[g]), g, icons[g] + ": a glyph of its own")
  }

  // --- actions: never destructive, argument lists -------------------------------------------
  function statusOf(state, root) { return Model.parse(line({ state: state, local_root: root })) }
  same(Model.actions(statusOf("not_running", null), false), ["start", "openWeb"], "stopped: start")
  same(Model.actions(statusOf("paused", "/r"), false), ["resume", "openFolder", "openWeb"], "paused: resume")
  same(Model.actions(statusOf("syncing", "/r"), false), ["pause", "openFolder", "openWeb"], "syncing: pause")
  same(Model.actions(statusOf("waiting", null), false), ["pause", "openWeb"], "no root: no folder to open")
  same(Model.actions(null, false), ["openWeb"], "no status yet")
  same(Model.actions(null, true), ["openWeb"], "pdrive missing")
  for (var t = 0; t < Model.STATES.length; t++) {
    var any = statusOf(Model.STATES[t], "/home/alice/Proton Drive")
    var offered = Model.actions(any, false)
    for (var a = 0; a < offered.length; a++) {
      var argv = Model.command("pdrive", offered[a], any)
      check(Array.isArray(argv) && argv.length >= 2, Model.STATES[t] + "/" + offered[a] + ": a command")
      if (!Array.isArray(argv)) continue
      check(argv.indexOf("reset") === -1 && argv.indexOf("--allow-deletions") === -1
            && argv.indexOf("stop") === -1,
            Model.STATES[t] + "/" + offered[a] + ": nothing destructive")
      check(argv[0] !== "sh" && argv[0] !== "bash" && argv.indexOf("-c") === -1,
            Model.STATES[t] + "/" + offered[a] + ": no shell")
    }
  }
  var hostileRoot = "/home/alice/Proton Drive $(touch pwned); rm -rf ~"
  same(Model.command("pdrive", "openFolder", statusOf("up_to_date", hostileRoot)),
       ["xdg-open", hostileRoot], "the folder is one argument")
  same(Model.command("/opt/pdrive", "pause", null), ["/opt/pdrive", "pause"], "pause")
  same(Model.command("pdrive", "resume", null), ["pdrive", "resume"], "resume")
  same(Model.command("pdrive", "start", null), ["pdrive", "start"], "start")
  same(Model.command("pdrive", "openWeb", null), ["xdg-open", "https://drive.proton.me"], "Proton Drive")
  same(Model.command("pdrive", "openFolder", statusOf("up_to_date", null)), null, "no folder without a root")
  same(Model.command("pdrive", "reset", null), null, "no reset")
  same(Model.followCommand("/x/pdrive"), ["/x/pdrive", "status", "--json", "--follow"], "the command followed")

  // --- settings and retries --------------------------------------------------------------
  same(Model.binaryOf(undefined, "/h"), "pdrive", "unset: pdrive")
  same(Model.binaryOf("  ", "/h"), "pdrive", "blank: pdrive")
  same(Model.binaryOf(" ~/.cargo/bin/pdrive ", "/home/alice"), "/home/alice/.cargo/bin/pdrive", "~/ expanded")
  same(Model.binaryOf("/usr/bin/pdrive", "/h"), "/usr/bin/pdrive", "a path is kept")
  same(Model.binaryOf(42, "/h"), "pdrive", "not text: pdrive")
  var delays = [0, 1, 2, 3, 4, 50, -3, NaN].map(Model.retryDelay)
  same(delays, [2000, 5000, 10000, 30000, 30000, 30000, 2000, 2000], "retry delays")

  // --- the real pdrive's line --------------------------------------------------------------
  var real = Model.parse(String(realLine || ""))
  check(real !== null, "the line of the real pdrive is parsed: " + realLine)
  if (real !== null) {
    same(real.state, "not_running", "the real pdrive with no daemon: not running")
    same(Model.actions(real, false), ["start", "openWeb"], "the real pdrive with no daemon: start")
  }
  return failures
}
