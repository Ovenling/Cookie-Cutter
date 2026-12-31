/* SPDX-License-Identifier: MIT
 * MIT License
 *
 * Copyright (c) 2026 Yan Li
 *
 * Permission is hereby granted, free of charge, to any person obtaining a copy
 * of this software and associated documentation files (the "Software"), to deal
 * in the Software without restriction, including without limitation the rights
 * to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
 * copies of the Software, and to permit persons to whom the Software is
 * furnished to do so, subject to the following conditions:
 *
 * The above copyright notice and this permission notice shall be included in all
 * copies or substantial portions of the Software.
 *
 * THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
 * IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
 * FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
 * AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
 * LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
 * OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
 * SOFTWARE.
 */
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

const OBJECT = '/ing/ovenl/CookieCutter/WindowTargets';
const INTERFACE = `
<node>
    <interface name="ing.ovenl.CookieCutter.WindowTargets1">
        <method name="GetSnapshot">
            <arg name="outputs" type="a(siiii)" direction="out"/>
            <arg name="windows" type="a(iiii)" direction="out"/>
        </method>
    </interface>
</node>`;
const CALL_TIMEOUT_MS = 75;
const MAX_OUTPUTS = 64;
const MAX_WINDOWS = 4096;
const TARGET_TYPES = new Set([
    Meta.WindowType.NORMAL,
    Meta.WindowType.DIALOG,
    Meta.WindowType.MODAL_DIALOG,
    Meta.WindowType.UTILITY,
]);

function callBus(destination, path, iface, method, args, cancellable) {
    const connection = Gio.DBus.session;
    return new Promise((resolve, reject) => {
        connection.call(destination, path, iface, method, args, null,
            Gio.DBusCallFlags.NO_AUTO_START, CALL_TIMEOUT_MS, cancellable, (_bus, result) => {
                try {
                    resolve(connection.call_finish(result).deepUnpack());
                } catch (error) {
                    reject(error);
                }
            });
    });
}

function desktopVisible() {
    return !Main.sessionMode.isLocked && !Main.screenShield?.locked && !Main.overview.visible;
}

function outputGeometry(logicalMonitors) {
    const outputs = [];
    const manager = global.backend.get_monitor_manager();
    for (const [x, y, , , , monitors] of logicalMonitors) {
        for (const [connector] of monitors) {
            if (outputs.length === MAX_OUTPUTS)
                throw new Error('Too many active outputs');
            const index = manager.get_monitor_for_connector(connector);
            if (index < 0)
                throw new Error('Monitor configuration changed');
            const rect = global.display.get_monitor_geometry(index);
            if (rect.x !== x || rect.y !== y)
                throw new Error('Monitor configuration changed');
            outputs.push([connector, rect.x, rect.y, rect.width, rect.height]);
        }
    }
    return outputs;
}

function visibleWindows() {
    const actors = global.get_window_actors();
    if (actors.length > MAX_WINDOWS)
        throw new Error('Too many windows');
    const windows = [];
    for (const actor of actors) {
        const window = actor.get_meta_window();
        if (actor.mapped && window && !window.is_override_redirect() &&
            window.get_wm_class() !== 'cookie-cutter' &&
            TARGET_TYPES.has(window.get_window_type()) && window.showing_on_its_workspace())
            windows.push(window);
    }
    return global.display.sort_windows_by_stacking(windows).reverse()
        .map(window => window.get_frame_rect())
        .filter(rect => rect.width > 0 && rect.height > 0)
        .map(rect => [rect.x, rect.y, rect.width, rect.height]);
}

export default class CookieCutterWindowTargets extends Extension {
    enable() {
        this._cancellable = new Gio.Cancellable();
        this._uid = new Gio.Credentials().get_unix_user();
        this._service = Gio.DBusExportedObject.wrapJSObject(INTERFACE, this);
        this._service.export(Gio.DBus.session, OBJECT);
    }

    disable() {
        this._cancellable?.cancel();
        this._service?.unexport();
        this._service = null;
        this._cancellable = null;
    }

    async GetSnapshotAsync(_parameters, invocation) {
        const cancellable = this._cancellable;
        if (!cancellable || !desktopVisible()) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                'Window geometry is unavailable outside the active desktop');
            return;
        }

        try {
            const sender = new GLib.Variant('(s)', [invocation.get_sender()]);
            const [uid] = await callBus('org.freedesktop.DBus', '/org/freedesktop/DBus',
                'org.freedesktop.DBus', 'GetConnectionUnixUser', sender, cancellable);
            if (uid !== this._uid) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                    'Window geometry requires the desktop user');
                return;
            }

            const [,, logicalMonitors] = await callBus('org.gnome.Mutter.DisplayConfig',
                '/org/gnome/Mutter/DisplayConfig', 'org.gnome.Mutter.DisplayConfig',
                'GetCurrentState', null, cancellable);
            if (cancellable.is_cancelled() || !desktopVisible()) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
                    'Window geometry is unavailable outside the active desktop');
                return;
            }

            const outputs = outputGeometry(logicalMonitors);
            const windows = visibleWindows();
            invocation.return_value(new GLib.Variant('(a(siiii)a(iiii))', [outputs, windows]));
        } catch {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed',
                'The desktop did not provide a window geometry snapshot');
        }
    }
}
