import QtQuick

// Minimal no-op bar plugin for Omarchy's Quickshell host while RuneShell owns
// the status bar. Exposes the scalar bar state properties read by remaining
// Quickshell services (dock, notifications, overlays) without creating any
// layer-shell windows or mounting Quickshell bar widgets.
Item {
  id: root
  visible: false

  property string omarchyPath: ""
  property var shell: null
  property var manifest: null
  property var barWidgetRegistry: null
  property var pluginRegistry: null
  property var barConfig: ({})

  property bool barHidden: false
  readonly property string position: barConfig && barConfig.position ? String(barConfig.position) : "top"
  readonly property bool vertical: position === "left" || position === "right"
  readonly property int barSize: vertical ? 28 : 26
  readonly property var screenBarSizes: ({})
  readonly property string fontFamily: "monospace"
  property var activePopout: null
  property bool requestedTransparent: false
  property real mistLevel: 0

  function barSizeFor(screenName) {
    return barSize
  }
}
