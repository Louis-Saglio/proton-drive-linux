import QtQuick
import qs.Commons

// Test double of Omarchy's Ui/KeyboardPanel.qml, copied over it in the test's private shell tree
// only. The real one is a layer-shell PanelWindow, which Quickshell cannot create off screen
// ("No PanelWindow backend loaded"); this one keeps its contract (the members Panel.qml uses,
// checked against the real file by crates/pdrive/tests/omarchy_plugin.rs) and builds the content
// the same way, lazily, the first time the panel opens, without a window.
Item {
  id: root

  required property Item anchorItem
  required property QtObject bar
  property var owner: null
  property int padding: Style.spacing.popupPadding
  property int contentWidth: Style.space(280)
  property int contentHeight: Style.space(200)
  property bool open: false
  property Item focusTarget: null
  property Component content: null
  property bool contentRequested: false
  readonly property Item loadedContent: contentLoader.item
  readonly property real loadedContentHeight: contentLoader.item ? contentLoader.item.implicitHeight : 0

  function ensureContent() {
    if (content) contentRequested = true
    return contentLoader.item
  }

  function fittedContentWidth(width, cap) {
    var desired = Math.max(1, Number(width) || 1)
    if (cap !== undefined && Number(cap) > 0) desired = Math.min(desired, Number(cap))
    return Math.round(desired)
  }

  function fittedContentHeight(implicitHeight, cap) {
    var desired = Math.max(padding * 2, (Number(implicitHeight) || 0) + padding * 2)
    if (cap !== undefined && Number(cap) > 0) desired = Math.min(desired, Number(cap))
    return Math.round(desired)
  }

  onOpenChanged: if (open && content) contentRequested = true

  width: contentWidth
  height: contentHeight

  Loader {
    id: contentLoader
    anchors.fill: parent
    anchors.margins: root.padding
    active: !!root.content && (root.open || root.contentRequested)
    sourceComponent: root.content
  }
}
