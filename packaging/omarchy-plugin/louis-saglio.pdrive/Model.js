.pragma library

// The widget's logic, kept pure so that tests/model-harness.qml can check it without a window.
// Everything that comes from pdrive is untrusted text: a file name in a problem can be anything
// a file name can be. It is parsed strictly, bounded, and only ever shown in plain-text items.

// The daemon's states (`pdrive status --json`, `state`), as crates/pdrive/src/ipc.rs names them.
var STATES = ["not_running", "starting", "up_to_date", "syncing", "paused", "offline",
              "waiting", "incomplete", "attention", "error"]

// One line of the widget's command longer than this is not one of pdrive's; it is dropped
// rather than parsed (the daemon caps its own lines at 1 MiB).
var MAX_LINE = 1048576
// Characters kept of one text from pdrive (a headline, a reason, a path, a problem).
var MAX_TEXT = 240
// Rows of problems and of files in progress shown in the panel; the rest is counted.
var MAX_ROWS = 10

var WEB_URL = "https://drive.proton.me"

// The command the widget keeps running: one JSON object per line, one line per change.
function followCommand(binary) {
  return [binary, "status", "--json", "--follow"]
}

// The binary from the widget's setting: `pdrive` (looked up in PATH) when unset or blank, `~/`
// expanded because Process does not run a shell.
function binaryOf(setting, home) {
  var value = typeof setting === "string" ? setting.trim() : ""
  if (value === "") return "pdrive"
  if (value.indexOf("~/") === 0 && typeof home === "string" && home !== "") return home + value.slice(1)
  return value
}

// Text from pdrive, made safe to show on one line: control and bidirectional-override characters
// dropped (a file name could reverse what follows it), line breaks turned into spaces, and at most
// `max` characters (code points) kept, with an ellipsis. Markup is left as it is: it is shown
// literally, never interpreted.
function plain(value, max) {
  var limit = typeof max === "number" && max > 0 ? max : MAX_TEXT
  var text = String(value === undefined || value === null ? "" : value)
  // A long line is cut first, so that the clean-up below never walks megabytes.
  if (text.length > limit * 4) text = text.slice(0, limit * 4)
  text = text.replace(/[\r\n\t]+/g, " ")
             .replace(/[\u0000-\u001f\u007f-\u009f‎‏‪-‮⁦-⁩]/g, "")
  var chars = codePoints(text)
  if (chars.length > limit) return chars.slice(0, limit - 1).join("") + "…"
  return text
}

// The characters of a text, a pair of UTF-16 surrogates kept together (the shell's JavaScript
// engine splits strings by code unit in Array.from, which would cut a character in two).
function codePoints(text) {
  var chars = []
  for (var i = 0; i < text.length; i++) {
    var code = text.charCodeAt(i)
    var next = i + 1 < text.length ? text.charCodeAt(i + 1) : 0
    if (code >= 0xD800 && code <= 0xDBFF && next >= 0xDC00 && next <= 0xDFFF) {
      chars.push(text.charAt(i) + text.charAt(i + 1))
      i++
    } else {
      chars.push(text.charAt(i))
    }
  }
  return chars
}

function isCount(value) {
  return typeof value === "number" && isFinite(value) && value >= 0 && Math.floor(value) === value
}

function isText(value) {
  return typeof value === "string"
}

// One line of `pdrive status --json --follow`, checked field by field; null when it is not a
// status (not JSON, not an object, an unknown state, a field of the wrong type). Lists are cut to
// MAX_ROWS with their full length kept, texts bounded.
function parse(line) {
  if (typeof line !== "string" || line.length === 0 || line.length > MAX_LINE) return null
  var value
  try {
    value = JSON.parse(line)
  } catch (error) {
    return null
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return null
  if (STATES.indexOf(value.state) === -1) return null
  if (!isText(value.text)) return null
  if (value.reason !== null && value.reason !== undefined && !isText(value.reason)) return null
  if (!isCount(value.syncing) || !isCount(value.held_deletions)) return null
  if (!Array.isArray(value.problems) || !Array.isArray(value.in_progress)) return null
  if (value.local_root !== null && value.local_root !== undefined && !isText(value.local_root)) return null
  var problems = []
  for (var i = 0; i < value.problems.length; i++) {
    var problem = value.problems[i]
    if (!problem || typeof problem !== "object" || !isText(problem.problem)) return null
    if (problems.length < MAX_ROWS) problems.push(plain(problem.problem))
  }
  var inProgress = []
  for (var j = 0; j < value.in_progress.length; j++) {
    if (!isText(value.in_progress[j])) return null
    if (inProgress.length < MAX_ROWS) inProgress.push(plain(value.in_progress[j]))
  }
  // Only an absolute path is ever opened: anything else could be read by xdg-open as an option.
  var root = isText(value.local_root) && value.local_root.charAt(0) === "/" ? value.local_root : ""
  return {
    state: value.state,
    text: plain(value.text),
    reason: isText(value.reason) ? plain(value.reason) : "",
    syncing: value.syncing,
    heldDeletions: value.held_deletions,
    problems: problems,
    problemCount: value.problems.length,
    inProgress: inProgress,
    localRoot: root
  }
}

// The icon for a status; null (no status yet, or pdrive could not be started) is `stopped`.
// Fewer icons than states: what needs the user shares one, and so does whatever is working.
function icon(status) {
  if (!status) return "stopped"
  switch (status.state) {
  case "up_to_date": return "up_to_date"
  case "starting":
  case "syncing": return "syncing"
  case "paused": return "paused"
  case "offline": return "offline"
  case "waiting":
  case "incomplete":
  case "attention": return "attention"
  case "error": return "error"
  default: return "stopped"
  }
}

// Material Design glyphs of the bar's Nerd Font, like the other widgets of the bar.
function glyph(iconName) {
  switch (iconName) {
  case "up_to_date": return String.fromCodePoint(0xF0160) // cloud-check
  case "syncing": return String.fromCodePoint(0xF063F) // cloud-sync
  case "paused": return String.fromCodePoint(0xF03E4) // pause
  case "offline": return String.fromCodePoint(0xF0164) // cloud-off-outline
  case "attention": return String.fromCodePoint(0xF09E0) // cloud-alert
  case "error": return String.fromCodePoint(0xF0028) // alert-circle
  default: return String.fromCodePoint(0xF0163) // cloud-outline: stopped
  }
}

function actionGlyph(action) {
  switch (action) {
  case "pause": return String.fromCodePoint(0xF03E4) // pause
  case "resume": return String.fromCodePoint(0xF040A) // play
  case "start": return String.fromCodePoint(0xF0425) // power
  case "openFolder": return String.fromCodePoint(0xF0770) // folder-open
  default: return String.fromCodePoint(0xF059F) // web
  }
}

// How the icon is drawn: `urgent` in the theme's urgent colour, `dim` faded, `normal` as the bar.
function tone(iconName) {
  if (iconName === "attention" || iconName === "error") return "urgent"
  if (iconName === "stopped" || iconName === "paused" || iconName === "offline") return "dim"
  return "normal"
}

// The headline as a catalogue key and the number it counts (-1: none), so that it is translated
// with its plural. `missing`: pdrive could not be started at all.
function headline(status, missing) {
  if (missing) return { key: "status.missing", count: -1 }
  if (!status) return { key: "status.connecting", count: -1 }
  switch (status.state) {
  case "not_running": return { key: "status.notRunning", count: -1 }
  case "starting": return { key: "status.starting", count: -1 }
  case "up_to_date": return { key: "status.upToDate", count: -1 }
  case "syncing": return { key: "status.syncing", count: status.syncing }
  case "paused": return { key: "status.paused", count: -1 }
  case "offline": return { key: "status.offline", count: -1 }
  case "waiting": return { key: "status.waiting", count: status.heldDeletions }
  case "incomplete": return { key: "status.incomplete", count: status.problemCount }
  case "attention": return { key: "status.attention", count: -1 }
  default: return { key: "status.error", count: -1 }
  }
}

// What the panel offers, in order. Nothing destructive: `reset` and confirming held deletions
// stay in the command line, where the user reads what they do.
function actions(status, missing) {
  var list = []
  if (!missing && status) {
    if (status.state === "not_running") list.push("start")
    else if (status.state === "paused") list.push("resume")
    else list.push("pause")
    if (status.localRoot !== "") list.push("openFolder")
  }
  list.push("openWeb")
  return list
}

// The argument list of an action (never a shell line: nothing from pdrive is ever interpreted),
// or null when the action does not apply to this status.
function command(binary, action, status) {
  switch (action) {
  case "pause": return [binary, "pause"]
  case "resume": return [binary, "resume"]
  case "start": return [binary, "start"]
  case "openFolder":
    return status && status.localRoot !== "" ? ["xdg-open", status.localRoot] : null
  case "openWeb": return ["xdg-open", WEB_URL]
  default: return null
  }
}

// Before starting the command again after it ended: a few seconds, longer each time it keeps
// failing, never a tight loop.
function retryDelay(failures) {
  var delays = [2000, 5000, 10000, 30000]
  var index = Math.max(0, Math.min(delays.length - 1, Math.floor(Number(failures) || 0)))
  return delays[index]
}
