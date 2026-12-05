// Headless harness for the widget, run by crates/pdrive/tests/omarchy_plugin.rs with
// QT_QPA_PLATFORM=offscreen in a private copy of the Omarchy shell tree (Commons, Ui), the
// plugin staged under plugin/, the way the installed plugin sees them. Nothing reaches the
// screen, the Wayland session or the real pdrive: the test gives it a fake pdrive and a fake
// xdg-open that only write their arguments to a log.
//
// It checks the pure logic first (model-checks.js), then drives the real Panel.qml through:
// pdrive missing, the fake's status lines, the command ending and started again after a pause,
// the actions, and the panel opened, whose texts from pdrive must all be plain text.
//
// Prints `HARNESS-FAIL <why>` for every failure and `HARNESS-DONE` at the end.
import QtQuick
import Quickshell
import Quickshell.Io
import "plugin" as Plugin
import "plugin/Model.js" as Model
import "model-checks.js" as Checks

ShellRoot {
  id: harness

  readonly property string fake: Quickshell.env("PDRIVE_TEST_FAKE")
  readonly property string missingBinary: Quickshell.env("PDRIVE_TEST_MISSING")
  readonly property string hostileName: Quickshell.env("PDRIVE_TEST_HOSTILE_NAME")
  readonly property string hostileRoot: Quickshell.env("PDRIVE_TEST_HOSTILE_ROOT")

  property int stage: 0
  property real stageStarted: Date.now()
  property real endedAt: 0
  property int failed: 0

  function fail(why) {
    failed++
    console.log("HARNESS-FAIL " + why)
  }

  function expect(condition, why) {
    if (!condition) fail(why)
  }

  function next() {
    stage++
    stageStarted = Date.now()
  }

  // The fakes' log as last read: FileView reloads it when it changes, the stages wait for it.
  function logLines() {
    return String(log.text() || "").split("\n").filter(function(l) { return l !== "" })
  }

  function count(lines, wanted) {
    return lines.filter(function(l) { return l === wanted }).length
  }

  // The panel's window is in the widget's data, not among its children.
  function keyboardPanel() {
    for (var i = 0; i < widget.data.length; i++) {
      var item = widget.data[i]
      if (item && item.loadedContent !== undefined && item.ensureContent !== undefined) return item
    }
    return null
  }

  function texts(item, into) {
    if (!item) return into
    if (item.textFormat !== undefined && item.text !== undefined && item.elide !== undefined) into.push(item)
    var children = item.children || []
    for (var i = 0; i < children.length; i++) texts(children[i], into)
    // Components loaded by a Loader (the hero's icon) hang off it as `item`.
    if (item.item && item.item !== item) texts(item.item, into)
    return into
  }

  Plugin.Panel {
    id: widget
    bar: null
    settings: ({ binary: harness.missingBinary })
  }

  FileView {
    id: log
    path: Quickshell.env("PDRIVE_TEST_LOG")
    printErrors: false
    blockLoading: true
    watchChanges: true
    onFileChanged: reload()
  }

  Timer {
    interval: 100
    repeat: true
    running: true
    onTriggered: harness.step()
  }

  function step() {
    var waited = Date.now() - stageStarted
    if (stage !== 0 && waited > 20000) {
      fail("timed out in stage " + stage + " (status " + JSON.stringify(widget.status)
           + ", missing " + widget.missing + ", log " + JSON.stringify(logLines()) + ")")
      finish()
      return
    }
    switch (stage) {
    case 0: {
      var failures = Checks.run(Model, Quickshell.env("PDRIVE_TEST_REAL_LINE"))
      for (var i = 0; i < failures.length; i++) fail("model: " + failures[i])
      console.log("HARNESS-MODEL " + failures.length + " failure(s)")
      next()
      return
    }
    case 1:
      // pdrive cannot be started: shown as missing, with nothing but the web to offer.
      if (!widget.missing) return
      expect(widget.iconName === "stopped", "missing: icon " + widget.iconName)
      expect(widget.headlineText === "pdrive not found (" + harness.missingBinary + ")",
             "missing: headline " + widget.headlineText)
      expect(JSON.stringify(widget.actionList) === JSON.stringify(["openWeb"]),
             "missing: actions " + JSON.stringify(widget.actionList))
      next()
      return
    case 2:
      // Tried again after a pause, never in a tight loop: 2 s, then 5 s.
      if (waited < 3000) return
      expect(widget.failures >= 1 && widget.failures <= 2, "missing: " + widget.failures + " attempts in 3 s")
      widget.settings = ({ binary: harness.fake })
      next()
      return
    case 3: {
      // The fake prints the real pdrive's first line, lines to reject, then a status.
      if (!widget.status || widget.status.state !== "syncing") return
      var status = widget.status
      expect(!widget.missing, "fake: still missing")
      expect(widget.iconName === "syncing", "fake: icon " + widget.iconName)
      expect(widget.tooltip === "Syncing 12 files", "fake: tooltip " + JSON.stringify(widget.tooltip))
      expect(status.inProgress.length === 10 && status.inProgress[0] === harness.hostileName,
             "fake: in progress " + JSON.stringify(status.inProgress))
      expect(status.problemCount === 12 && status.problems.length === 10,
             "fake: problems " + status.problemCount + "/" + status.problems.length)
      expect(status.localRoot === harness.hostileRoot, "fake: root " + status.localRoot)
      expect(JSON.stringify(widget.actionList) === JSON.stringify(["pause", "openFolder", "openWeb"]),
             "fake: actions " + JSON.stringify(widget.actionList))
      next()
      return
    }
    case 4:
      // The fake's first run ends: its status is stale, the command starts again later.
      if (widget.status !== null) return
      expect(!widget.missing, "ended: shown as missing")
      endedAt = Date.now()
      next()
      return
    case 5: {
      if (!widget.status || widget.status.state !== "syncing") return
      var gap = Date.now() - endedAt
      expect(gap >= 1500, "started again after " + gap + " ms")
      next()
      return
    }
    case 6: {
      // The log catches up with the second start; a third would be a loop.
      var lines = logLines()
      if (count(lines, "pdrive status --json --follow") < 2) return
      if (waited < 1000) return
      expect(count(lines, "pdrive status --json --follow") === 2,
             "followed twice: " + JSON.stringify(lines))
      widget.act("pause")
      widget.act("openFolder")
      next()
      return
    }
    case 7: {
      var acted = logLines()
      if (count(acted, "pdrive pause") < 1 || count(acted, "xdg-open " + harness.hostileRoot) < 1) return
      expect(count(acted, "pdrive pause") === 1, "paused once: " + JSON.stringify(acted))
      expect(count(acted, "xdg-open " + harness.hostileRoot) === 1, "one folder opened: " + JSON.stringify(acted))
      widget.open()
      next()
      return
    }
    case 8: {
      var panel = keyboardPanel()
      if (!panel) {
        fail("no keyboard panel in the widget")
        finish()
        return
      }
      if (!panel.loadedContent) return
      // Let the repeaters build their rows.
      if (waited < 500) return
      var all = texts(panel.loadedContent, [])
      var fromPdrive = all.filter(function(t) {
        var text = String(t.text)
        return text.indexOf("<b>") !== -1 || text.indexOf("R&D") !== -1 || text.indexOf("pwned") !== -1
      })
      expect(fromPdrive.length >= 10, "texts from pdrive shown: " + fromPdrive.length)
      for (var j = 0; j < fromPdrive.length; j++)
        expect(fromPdrive[j].textFormat === Text.PlainText, "not plain text: " + fromPdrive[j].text)
      expect(all.some(function(t) { return t.text === harness.hostileName }), "the hostile name is shown as it is")
      expect(all.some(function(t) { return String(t.text).indexOf("… and 2 more") === 0 }),
             "the files in progress not listed are counted")
      expect(all.some(function(t) { return String(t.text).indexOf("… and 2 more (pdrive status") === 0 }),
             "the problems not listed are counted")
      widget.close()
      next()
      return
    }
    default:
      finish()
    }
  }

  function finish() {
    console.log(failed === 0 ? "HARNESS-DONE ok" : "HARNESS-DONE " + failed + " failure(s)")
    Qt.quit()
  }
}
