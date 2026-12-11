// Kestrel for GNOME Shell:
//  - an on-screen display service, so Kestrel's shortcuts can use GNOME's own
//    volume-style pop-up (GNOME only lets its components call the OSD), and
//  - a Quick Settings tile: mode, fan speed, full speed, keyboard light.
//
// OSD D-Bus method on the session bus:
//   io.github.kestrel.Osd.Show(icon: s, label: s, level: d)   level 0..1, < 0 hides the bar
// The tile talks to kestreld on the system bus, like kestrelctl does.

import GObject from 'gi://GObject';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import St from 'gi://St';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';
import {QuickMenuToggle, SystemIndicator} from 'resource:///org/gnome/shell/ui/quickSettings.js';
import {Slider} from 'resource:///org/gnome/shell/ui/slider.js';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';

const OSD_IFACE = `
<node>
  <interface name="io.github.kestrel.Osd">
    <method name="Show">
      <arg type="s" direction="in" name="icon"/>
      <arg type="s" direction="in" name="label"/>
      <arg type="d" direction="in" name="level"/>
    </method>
  </interface>
</node>`;

const DAEMON_IFACE = `
<node>
  <interface name="io.github.kestrel.Daemon">
    <method name="Status"><arg type="s" direction="out"/></method>
    <method name="Profiles"><arg type="s" direction="out"/></method>
    <method name="Settings"><arg type="s" direction="out"/></method>
    <method name="SetProfile"><arg type="s" direction="in"/></method>
    <method name="SetLighting"><arg type="s" direction="in"/></method>
    <method name="SetManualFans">
      <arg type="b" direction="in"/><arg type="d" direction="in"/><arg type="d" direction="in"/>
    </method>
    <signal name="ProfileChanged">
      <arg type="s"/><arg type="u"/><arg type="b"/>
    </signal>
  </interface>
</node>`;
const DaemonProxy = Gio.DBusProxy.makeProxyWrapper(DAEMON_IFACE);

const SLOT_ICONS = ['power-profile-power-saver-symbolic', 'power-profile-balanced-symbolic', 'power-profile-performance-symbolic'];

function showOsd(gicon, label, level) {
    const lvl = level >= 0 ? Math.min(level, 1) : null;
    const osd = Main.osdWindowManager;
    // GNOME 48+ has showAll(); older releases use show(monitorIndex, ...).
    if (typeof osd.showAll === 'function')
        osd.showAll(gicon, label, lvl, 1);
    else
        osd.show(-1, gicon, label, lvl, 1);
}

class OsdService {
    constructor(fanIcon) {
        this._fan = fanIcon;
    }

    Show(icon, label, level) {
        // GNOME's icon theme has no fan, so Kestrel ships its own symbolic one.
        const gicon = !icon || icon.startsWith('kestrel-fan') ? this._fan : Gio.ThemedIcon.new(icon);
        showOsd(gicon, label, level);
    }
}

/** A menu row with an icon and a slider that calls `onSet(value 0..1)` when the user lets go. */
function sliderRow(gicon, onSet) {
    const item = new PopupMenu.PopupBaseMenuItem({activate: false});
    item.add_child(new St.Icon({gicon, style_class: 'popup-menu-icon'}));
    const slider = new Slider(0);
    slider.x_expand = true;
    item.add_child(slider);
    item.slider = slider;
    item.busy = false;
    item.quiet = false;
    let timer = 0;
    slider.connect('drag-begin', () => (item.busy = true));
    slider.connect('drag-end', () => {
        item.busy = false;
        onSet(slider.value);
    });
    // Keyboard and scroll changes: apply after a short pause.
    slider.connect('notify::value', () => {
        if (item.busy || item.quiet)
            return;
        if (timer)
            GLib.source_remove(timer);
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 300, () => {
            timer = 0;
            onSet(slider.value);
            return GLib.SOURCE_REMOVE;
        });
    });
    item.connect('destroy', () => timer && GLib.source_remove(timer));
    return item;
}

const KestrelToggle = GObject.registerClass(
class KestrelToggle extends QuickMenuToggle {
    _init(fanIcon, daemon) {
        super._init({title: 'Fans', subtitle: 'Kestrel', gicon: fanIcon, toggleMode: false});
        this._d = daemon;
        this._fanIcon = fanIcon;
        this._status = null;
        this._lighting = null;
        this._names = {};
        this.menu.setHeader(fanIcon, 'Kestrel', 'Fans, power mode and keyboard light');

        this._modes = new PopupMenu.PopupMenuSection();
        this.menu.addMenuItem(this._modes);

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem('Fans'));
        this._fan = sliderRow(fanIcon, v => this._call('SetManualFans', true, Math.round(v * 100), Math.round(v * 100)));
        this.menu.addMenuItem(this._fan);
        this._full = new PopupMenu.PopupSwitchMenuItem('Full speed', false);
        this._full.connect('toggled', (_i, on) => this._call('SetManualFans', on, 100, 100));
        this.menu.addMenuItem(this._full);
        this._auto = new PopupMenu.PopupMenuItem('Back to automatic (follow the mode)');
        this._auto.connect('activate', () => this._call('SetManualFans', false, 0, 0));
        this.menu.addMenuItem(this._auto);

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem('Keyboard light'));
        this._kbd = sliderRow(Gio.ThemedIcon.new('keyboard-brightness-symbolic'), v => this._setKeyboard(v));
        this.menu.addMenuItem(this._kbd);

        this.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        const open = new PopupMenu.PopupMenuItem('Open Kestrel');
        open.connect('activate', () => {
            try {
                Gio.DesktopAppInfo.new('io.github.kestrel.desktop')?.launch([], null);
            } catch (e) {
                logError(e, 'Kestrel: cannot open the app');
            }
        });
        this.menu.addMenuItem(open);

        // Clicking the tile itself: manual at the current speed, or back to automatic.
        this.connect('clicked', () => {
            if (!this._status)
                return;
            if (this._status.manual_fans) {
                this._call('SetManualFans', false, 0, 0);
            } else {
                const now = Math.max(...(this._status.fan_duty ?? [0]));
                const pct = Math.min(100, Math.ceil(now / 10) * 10);
                this._call('SetManualFans', true, pct, pct);
            }
        });
        this.menu.connect('open-state-changed', (_m, isOpen) => isOpen && this.refresh(true));
    }

    async _call(method, ...args) {
        try {
            await this._d[`${method}Async`](...args);
        } catch (e) {
            logError(e, `Kestrel: ${method} failed`);
        }
        this.refresh(true);
    }

    async _setKeyboard(v) {
        if (!this._lighting)
            return;
        const pct = Math.round(v * 100);
        const l = {...this._lighting, on: pct > 0, brightness: pct > 0 ? pct : this._lighting.brightness};
        await this._call('SetLighting', JSON.stringify(l));
    }

    async refresh(full = false) {
        try {
            const [json] = await this._d.StatusAsync();
            this._status = JSON.parse(json);
            if (full || !Object.keys(this._names).length) {
                const [profiles] = await this._d.ProfilesAsync();
                this._names = Object.fromEntries(JSON.parse(profiles).map(p => [p.id, p.name]));
                const [settings] = await this._d.SettingsAsync();
                this._lighting = JSON.parse(settings).lighting ?? null;
            }
        } catch (e) {
            this.subtitle = 'Kestrel not running';
            return;
        }
        this._render();
    }

    _render() {
        const s = this._status;
        const manual = s.manual_fans ? Math.max(...s.manual_fans) : null;
        const now = Math.round(Math.max(...(s.fan_duty ?? [0])));
        const mode = this._names[s.active] ?? s.active ?? '';
        this.checked = manual !== null;
        this.title = mode || 'Fans';
        this.subtitle = manual === null ? `Fans auto · ${now}%` : manual >= 100 ? 'Fans full speed' : `Fans ${Math.round(manual)}% (manual)`;
        this.menu.setHeader(this._fanIcon, mode ? `Kestrel · ${mode}` : 'Kestrel', this.subtitle);

        this._modes.removeAll();
        (s.slots ?? []).forEach((id, i) => {
            const item = new PopupMenu.PopupImageMenuItem(this._names[id] ?? id, SLOT_ICONS[Math.min(i, 2)]);
            item.setOrnament(id === s.active ? PopupMenu.Ornament.CHECK : PopupMenu.Ornament.NONE);
            item.connect('activate', () => this._call('SetProfile', id));
            this._modes.addMenuItem(item);
        });

        if (!this._fan.busy) {
            this._fan.quiet = true;
            this._fan.slider.value = (manual ?? now) / 100;
            this._fan.quiet = false;
        }
        this._full.setToggleState(manual !== null && manual >= 100);
        this._auto.sensitive = manual !== null;
        if (this._lighting && !this._kbd.busy) {
            this._kbd.quiet = true;
            this._kbd.slider.value = this._lighting.on ? this._lighting.brightness / 100 : 0;
            this._kbd.quiet = false;
        }
    }
});

const KestrelIndicator = GObject.registerClass(
class KestrelIndicator extends SystemIndicator {
    _init(fanIcon, daemon) {
        super._init();
        // A small fan in the top bar while the fans are under manual control.
        this._icon = this._addIndicator();
        this._icon.gicon = fanIcon;
        this.toggle = new KestrelToggle(fanIcon, daemon);
        this.quickSettingsItems.push(this.toggle);
        this.toggle.bind_property('checked', this._icon, 'visible', GObject.BindingFlags.SYNC_CREATE);
    }
});

export default class KestrelExtension extends Extension {
    enable() {
        this._fanIcon = Gio.FileIcon.new(this.dir.get_child('icons').get_child('kestrel-fan-symbolic.svg'));

        this._exported = Gio.DBusExportedObject.wrapJSObject(OSD_IFACE, new OsdService(this._fanIcon));
        this._exported.export(Gio.DBus.session, '/io/github/kestrel/Osd');
        this._nameId = Gio.bus_own_name_on_connection(
            Gio.DBus.session, 'io.github.kestrel.Osd', Gio.BusNameOwnerFlags.NONE, null, null);

        // The Quick Settings tile, once kestreld answers on the system bus.
        new DaemonProxy(Gio.DBus.system, 'io.github.kestrel.Daemon', '/io/github/kestrel/Daemon', (proxy, error) => {
            if (error || !this._exported) // no daemon, or disabled meanwhile
                return;
            this._daemon = proxy;
            this._indicator = new KestrelIndicator(this._fanIcon, proxy);
            Main.panel.statusArea.quickSettings.addExternalIndicator(this._indicator);
            this._signal = proxy.connectSignal('ProfileChanged', () => this._indicator?.toggle.refresh(true));
            this._indicator.toggle.refresh(true);
            // Keep the subtitle current; the daemon caches Status, so this is cheap.
            this._timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 3, () => {
                this._indicator?.toggle.refresh();
                return GLib.SOURCE_CONTINUE;
            });
        }, null, Gio.DBusProxyFlags.DO_NOT_AUTO_START);
    }

    disable() {
        if (this._timer) {
            GLib.source_remove(this._timer);
            this._timer = 0;
        }
        if (this._signal && this._daemon)
            this._daemon.disconnectSignal(this._signal);
        this._signal = null;
        this._daemon = null;
        if (this._indicator) {
            this._indicator.quickSettingsItems.forEach(i => i.destroy());
            this._indicator.destroy();
            this._indicator = null;
        }
        if (this._nameId) {
            Gio.bus_unown_name(this._nameId);
            this._nameId = 0;
        }
        this._exported?.unexport();
        this._exported = null;
    }
}
