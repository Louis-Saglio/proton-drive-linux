import QtQuick
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "Model.js" as Model

// pdrive's status in the Omarchy bar, like Dropbox's icon in a tray: an icon per state, the
// headline as its tooltip, and a panel with the details and the everyday actions.
//
// One long-running command feeds it, `pdrive status --json --follow`: one JSON line now and one
// at each change, pushed by the daemon (nothing is polled). Every text in it is untrusted (file
// names, error messages): parsed and bounded by Model.js, and only ever shown with
// `textFormat: Text.PlainText`. Commands are argument lists, never shell lines.
Panel {
  id: root
  ipcTarget: "louis-saglio.pdrive"

  // The last status pdrive printed; null before the first one, and once its command ended.
  property var status: null
  // pdrive could not be started at all: not installed, or a wrong path in the settings.
  property bool missing: false
  // Ends of the command in a row without a status in between, for the retry delay.
  property int failures: 0
  property bool followStarted: false
  // The keyboard cursor in the list of actions.
  property int cursor: 0
  property bool cursorActive: false

  readonly property string binary: Model.binaryOf(setting("binary", "pdrive"), Quickshell.env("HOME"))
  readonly property string iconName: missing ? "stopped" : Model.icon(status)
  readonly property string tone: Model.tone(iconName)
  readonly property string headlineText: headline()
  readonly property string reasonText: !missing && status ? status.reason : ""
  readonly property string tooltip: reasonText !== "" ? headlineText + "\n" + reasonText : headlineText
  readonly property var actionList: Model.actions(status, missing)

  readonly property color foreground: bar ? bar.foreground : Commons.Color.foreground
  readonly property color urgent: bar ? bar.urgent : Commons.Color.urgent
  readonly property color dim: Qt.darker(foreground, 1.55)
  readonly property string fontFamily: bar ? bar.fontFamily : Style.font.family

  function headline() {
    var line = Model.headline(status, missing)
    if (line.key === "status.missing") return strings.t(line.key).arg(Model.plain(binary))
    if (line.count < 0) return strings.t(line.key)
    return strings.tn(line.key, line.count).arg(Commons.I18n.formatNumber(line.count))
  }

  function actionLabel(action) {
    return strings.t("action." + action)
  }

  function receive(line) {
    var parsed = Model.parse(line)
    if (parsed === null) return
    status = parsed
    missing = false
    failures = 0
  }

  function act(action) {
    var argv = Model.command(binary, action, status)
    if (argv === null) return
    Quickshell.execDetached(argv)
    // The folder and the browser open elsewhere; pause, resume and start show their effect here.
    if (action === "openFolder" || action === "openWeb") close()
  }

  function followEnded() {
    // Never started: no such program. Started then ended: its last status is stale.
    if (!followStarted) missing = true
    followStarted = false
    status = null
    retry.interval = Model.retryDelay(failures)
    failures++
    retry.restart()
  }

  // The command is set here rather than bound: a binding could still hold the old program when
  // a new one in the settings starts it.
  function startFollow() {
    follow.command = Model.followCommand(binary)
    follow.running = true
  }

  // A new program in the settings: the running one is stopped (its end starts the new one after
  // the usual pause), or the new one started now.
  function restartFollow() {
    retry.stop()
    status = null
    missing = false
    failures = 0
    if (follow.running) follow.running = false
    else startFollow()
  }

  function moveCursor(dy) {
    if (!cursorActive) { cursorActive = true; return }
    cursor = Math.max(0, Math.min(actionList.length - 1, cursor + dy))
  }

  onBinaryChanged: restartFollow()
  Component.onCompleted: startFollow()
  onActionListChanged: cursor = Math.max(0, Math.min(cursor, actionList.length - 1))
  onOpenedChanged: if (opened) {
    cursorActive = false
    cursor = 0
  }

  implicitWidth: button.implicitWidth
  implicitHeight: button.implicitHeight

  Commons.Translations {
    id: strings
    directory: Qt.resolvedUrl("i18n")
  }

  Process {
    id: follow
    running: false
    stdout: SplitParser {
      onRead: function(line) { root.receive(line) }
    }
    onStarted: root.followStarted = true
    onRunningChanged: if (!running) root.followEnded()
  }

  Timer {
    id: retry
    repeat: false
    onTriggered: root.startFollow()
  }

  BarIconButton {
    id: button
    anchors.fill: parent
    bar: root.bar
    text: Model.glyph(root.iconName)
    active: root.tone === "urgent"
    dimmed: root.tone === "dim"
    tooltipText: root.tooltip
    onPressed: function(buttonCode) { root.toggle() }
  }

  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    focusTarget: panel.loadedContent
    contentWidth: panel.fittedContentWidth(Style.space(360))
    contentHeight: panel.fittedContentHeight(panel.loadedContentHeight, Style.space(560))

    content: PanelKeyCatcher {
      id: keys
      anchors.fill: parent
      implicitHeight: column.implicitHeight
      onMoveRequested: function(dx, dy) { if (dy !== 0) root.moveCursor(dy) }
      onActivateRequested: if (root.cursorActive && root.cursor < root.actionList.length) root.act(root.actionList[root.cursor])
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }

      Flickable {
        anchors.fill: parent
        contentWidth: width
        contentHeight: column.implicitHeight
        clip: true
        boundsBehavior: Flickable.StopAtBounds
        interactive: contentHeight > height

        Column {
          id: column
          width: parent.width
          spacing: Style.space(10)

          PanelHero {
            width: parent.width
            title: root.headlineText
            meta: strings.t("panel.title")
            foreground: root.foreground
            fontFamily: root.fontFamily
            iconComponent: Component {
              Text {
                textFormat: Text.PlainText
                text: Model.glyph(root.iconName)
                color: root.tone === "urgent" ? root.urgent : (root.tone === "dim" ? root.dim : root.foreground)
                font.family: root.fontFamily
                font.pixelSize: Style.font.display
              }
            }
          }

          Text {
            objectName: "reason"
            visible: root.reasonText !== ""
            width: parent.width
            textFormat: Text.PlainText
            text: root.reasonText
            color: root.tone === "urgent" ? root.urgent : root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.bodySmall
            wrapMode: Text.Wrap
          }

          Text {
            visible: root.missing
            width: parent.width
            textFormat: Text.PlainText
            text: strings.t("panel.missingHint")
            color: root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.bodySmall
            wrapMode: Text.Wrap
          }

          Text {
            visible: !root.missing && root.status !== null && root.status.state === "waiting"
            width: parent.width
            textFormat: Text.PlainText
            text: strings.t("panel.confirmHint")
            color: root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.bodySmall
            wrapMode: Text.Wrap
          }

          PanelSeparator {
            visible: inProgress.visible
            foreground: root.foreground
          }

          Column {
            id: inProgress
            visible: !root.missing && root.status !== null && root.status.inProgress.length > 0
            width: parent.width
            spacing: Style.space(4)

            PanelSectionHeader {
              text: strings.t("panel.inProgress")
              foreground: root.foreground
              fontFamily: root.fontFamily
            }

            Repeater {
              model: inProgress.visible ? root.status.inProgress : []
              Text {
                required property var modelData
                width: inProgress.width
                textFormat: Text.PlainText
                text: modelData
                color: root.foreground
                font.family: root.fontFamily
                font.pixelSize: Style.font.bodySmall
                elide: Text.ElideMiddle
              }
            }

            Text {
              readonly property int more: inProgress.visible ? root.status.syncing - root.status.inProgress.length : 0
              visible: more > 0
              width: inProgress.width
              textFormat: Text.PlainText
              text: strings.tn("panel.more", more).arg(Commons.I18n.formatNumber(more))
              color: root.dim
              font.family: root.fontFamily
              font.pixelSize: Style.font.caption
            }
          }

          PanelSeparator {
            visible: problems.visible
            foreground: root.foreground
          }

          Column {
            id: problems
            visible: !root.missing && root.status !== null && root.status.problems.length > 0
            width: parent.width
            spacing: Style.space(4)

            PanelSectionHeader {
              text: strings.t("panel.problems")
              foreground: root.foreground
              fontFamily: root.fontFamily
            }

            Repeater {
              model: problems.visible ? root.status.problems : []
              Text {
                required property var modelData
                width: problems.width
                textFormat: Text.PlainText
                text: modelData
                color: root.foreground
                font.family: root.fontFamily
                font.pixelSize: Style.font.bodySmall
                wrapMode: Text.Wrap
                maximumLineCount: 3
                elide: Text.ElideRight
              }
            }

            Text {
              readonly property int more: problems.visible ? root.status.problemCount - root.status.problems.length : 0
              visible: more > 0
              width: problems.width
              textFormat: Text.PlainText
              text: strings.tn("panel.moreProblems", more).arg(Commons.I18n.formatNumber(more))
              color: root.dim
              font.family: root.fontFamily
              font.pixelSize: Style.font.caption
              wrapMode: Text.Wrap
            }
          }

          PanelSeparator {
            foreground: root.foreground
          }

          Column {
            width: parent.width
            spacing: Style.space(4)

            Repeater {
              model: root.actionList
              Button {
                required property var modelData
                required property int index
                width: parent.width
                leftAlign: true
                foreground: root.foreground
                fontFamily: root.fontFamily
                iconText: Model.actionGlyph(modelData)
                text: root.actionLabel(modelData)
                hasCursor: root.cursorActive && root.cursor === index
                onHovered: function(isHovered) {
                  if (!isHovered) return
                  root.cursorActive = true
                  root.cursor = index
                }
                onClicked: root.act(modelData)
              }
            }
          }

          Text {
            width: parent.width
            textFormat: Text.PlainText
            text: strings.t("panel.thirdParty")
            color: root.dim
            font.family: root.fontFamily
            font.pixelSize: Style.font.caption
            wrapMode: Text.Wrap
          }
        }
      }
    }
  }
}
