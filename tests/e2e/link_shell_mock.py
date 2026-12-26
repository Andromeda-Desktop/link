#!/usr/bin/env python3
"""A stand-in for the shell's org.freedesktop.Notifications and org.freedesktop.ScreenSaver on the session bus. Logs
each call as a JSON line to LOG. Notification ids and inhibit cookies count up from FIRST, so those of a restarted one
can differ. Reads commands from stdin: `invoke ID KEY` emits ActionInvoked, `lock on|off` sets the lock state and emits
ActiveChanged.

Usage: link_shell_mock.py LOG FIRST    (runs until killed)
"""
import json
import sys

from gi.repository import Gio, GLib

NOTIFICATIONS = "org.freedesktop.Notifications"
SCREENSAVER = "org.freedesktop.ScreenSaver"
XML = """
<node>
  <interface name="org.freedesktop.Notifications">
    <method name="GetCapabilities"><arg type="as" direction="out"/></method>
    <method name="Notify">
      <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
      <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
      <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
    </method>
    <method name="CloseNotification"><arg type="u" direction="in"/></method>
    <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
    <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
  </interface>
  <interface name="org.freedesktop.ScreenSaver">
    <method name="GetActive"><arg type="b" direction="out"/></method>
    <method name="Inhibit">
      <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="u" direction="out"/>
    </method>
    <method name="UnInhibit"><arg type="u" direction="in"/></method>
    <signal name="ActiveChanged"><arg type="b"/></signal>
  </interface>
</node>
"""

log = open(sys.argv[1], "a", buffering=1)
next_id = int(sys.argv[2])
locked = False
bus = Gio.bus_get_sync(Gio.BusType.SESSION)


def path(interface):
    return "/" + interface.replace(".", "/")


def record(event, **fields):
    log.write(json.dumps({"event": event, **fields}) + "\n")


def emit(interface, name, signature, *args):
    bus.emit_signal(None, path(interface), interface, name, GLib.Variant(signature, args))


def call(_connection, _sender, _path, _interface, method, params, invocation):
    global next_id
    reply = None
    if method == "GetCapabilities":
        reply = GLib.Variant("(as)", (["actions", "body"],))
    elif method == "Notify":
        app, replaces, _, summary, body, actions, hints, _ = params.unpack()
        shown = replaces or next_id
        next_id += replaces == 0
        record("notify", id=shown, app=app, summary=summary, body=body, actions=actions,
               quiet="suppress-sound" in hints)
        reply = GLib.Variant("(u)", (shown,))
    elif method == "CloseNotification":
        (shown,) = params.unpack()
        record("close", id=shown)
        emit(NOTIFICATIONS, "NotificationClosed", "(uu)", shown, 3)
    elif method == "GetActive":
        reply = GLib.Variant("(b)", (locked,))
    elif method == "Inhibit":
        record("inhibit", id=next_id)
        reply = GLib.Variant("(u)", (next_id,))
        next_id += 1
    elif method == "UnInhibit":
        record("uninhibit", id=params.unpack()[0])
    invocation.return_value(reply)


def command(_channel, _condition):
    global locked
    words = sys.stdin.readline().split()
    if not words:
        return False
    if words[0] == "invoke":
        emit(NOTIFICATIONS, "ActionInvoked", "(us)", int(words[1]), words[2])
    elif words[0] == "lock":
        locked = words[1] == "on"
        emit(SCREENSAVER, "ActiveChanged", "(b)", locked)
    return True


for interface in Gio.DBusNodeInfo.new_for_xml(XML).interfaces:
    bus.register_object(path(interface.name), interface, call, None, None)
    Gio.bus_own_name_on_connection(bus, interface.name, Gio.BusNameOwnerFlags.NONE,
                                   lambda _bus, name: record("ready", name=name), None)
GLib.io_add_watch(GLib.IOChannel.unix_new(sys.stdin.fileno()), GLib.IO_IN | GLib.IO_HUP, command)
GLib.MainLoop().run()
