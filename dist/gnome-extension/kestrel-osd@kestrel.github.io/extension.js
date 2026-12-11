// Kestrel OSD: shows Kestrel's fan changes in GNOME's own on-screen display,
// the same pop-up the volume and brightness keys use.
//
// GNOME Shell only lets its own components call the OSD, so Kestrel ships
// this tiny extension. It exports one D-Bus method on the session bus:
//   io.github.kestrel.Osd.Show(icon: s, label: s, level: d)   level 0..1, < 0 hides the bar
// `kestrelctl fan --osd ...` calls it and falls back to a notification
// when the extension is not running.

import Gio from 'gi://Gio';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const IFACE = `
<node>
  <interface name="io.github.kestrel.Osd">
    <method name="Show">
      <arg type="s" direction="in" name="icon"/>
      <arg type="s" direction="in" name="label"/>
      <arg type="d" direction="in" name="level"/>
    </method>
  </interface>
</node>`;

class OsdService {
    constructor(dir) {
        // GNOME's icon theme has no fan, so Kestrel ships its own symbolic one.
        this._fan = Gio.FileIcon.new(dir.get_child('icons').get_child('kestrel-fan-symbolic.svg'));
    }

    Show(icon, label, level) {
        const gicon = !icon || icon.startsWith('kestrel-fan') ? this._fan : Gio.ThemedIcon.new(icon);
        const lvl = level >= 0 ? Math.min(level, 1) : null;
        const osd = Main.osdWindowManager;
        // GNOME 48+ has showAll(); older releases use show(monitorIndex, ...).
        if (typeof osd.showAll === 'function')
            osd.showAll(gicon, label, lvl, 1);
        else
            osd.show(-1, gicon, label, lvl, 1);
    }
}

export default class KestrelOsd extends Extension {
    enable() {
        this._exported = Gio.DBusExportedObject.wrapJSObject(IFACE, new OsdService(this.dir));
        this._exported.export(Gio.DBus.session, '/io/github/kestrel/Osd');
        this._nameId = Gio.bus_own_name_on_connection(
            Gio.DBus.session, 'io.github.kestrel.Osd', Gio.BusNameOwnerFlags.NONE, null, null);
    }

    disable() {
        if (this._nameId) {
            Gio.bus_unown_name(this._nameId);
            this._nameId = 0;
        }
        this._exported?.unexport();
        this._exported = null;
    }
}
