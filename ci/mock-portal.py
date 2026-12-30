#!/usr/bin/env python3
"""Stand-in for the desktop portal, for tests without a desktop.

Logs every call and whether the picker is open. Real portals close the sessions
and requests of a client that leaves the bus, so this one does the same.
The picker answers after a moment, unless MOCK_PORTAL_HOLD names an existing file.
A valid restore token skips the picker and is replaced by a new one.
MOCK_PORTAL_NODES are the PipeWire nodes of the windows, separated by commas.
Also answers like KWin, which knows the processes of these windows.
"""
import os
import socket
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

PATH = "/org/freedesktop/portal/desktop"
XML = """<node>
<interface name="org.freedesktop.portal.ScreenCast">
 <method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="SelectSources"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="Start"><arg type="o" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="OpenPipeWireRemote"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="h" direction="out"/></method>
 <property name="version" type="u" access="read"/>
 <property name="AvailableSourceTypes" type="u" access="read"/>
 <property name="AvailableCursorModes" type="u" access="read"/>
</interface>
<interface name="org.freedesktop.portal.RemoteDesktop">
 <method name="CreateSession"><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="SelectDevices"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="Start"><arg type="o" direction="in"/><arg type="s" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <method name="NotifyPointerMotionAbsolute"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="u" direction="in"/><arg type="d" direction="in"/><arg type="d" direction="in"/></method>
 <method name="NotifyPointerButton"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/></method>
 <method name="NotifyPointerAxis"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="d" direction="in"/><arg type="d" direction="in"/></method>
 <method name="NotifyKeyboardKeycode"><arg type="o" direction="in"/><arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/></method>
 <property name="version" type="u" access="read"/>
 <property name="AvailableDeviceTypes" type="u" access="read"/>
</interface>
<interface name="org.freedesktop.portal.Inhibit">
 <method name="Inhibit"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="a{sv}" direction="in"/><arg type="o" direction="out"/></method>
 <property name="version" type="u" access="read"/>
</interface>
<interface name="org.freedesktop.portal.Session"><method name="Close"/><signal name="Closed"><arg type="a{sv}"/></signal></interface>
<interface name="org.freedesktop.portal.Request"><method name="Close"/><signal name="Response"><arg type="u"/><arg type="a{sv}"/></signal></interface>
<interface name="org.kde.krunner1">
 <method name="Match"><arg type="s" direction="in"/><arg type="a(sssida{sv})" direction="out"/></method>
</interface>
<interface name="org.kde.KWin">
 <method name="getWindowInfo"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
</interface>
</node>"""
INFO = {i.name.rsplit(".", 1)[1]: i for i in Gio.DBusNodeInfo.new_for_xml(XML).interfaces}

start = time.monotonic()
sessions = {}  # path -> (sender, registration, options of SelectSources)
pickers = {}  # session path -> (sender, request path)
tokens = set()


def log(*words):
    print(f"{time.monotonic() - start:7.3f}", *words, flush=True)


def close_session(path):
    if path in sessions:
        conn.unregister_object(sessions.pop(path)["registration"])
        log("session closed")
    if pickers.pop(path, None):
        log("picker closed")


def respond(sender, request, code, results):
    body = GLib.Variant("(ua{sv})", (code, results))
    conn.emit_signal(sender, request, "org.freedesktop.portal.Request", "Response", body)
    return False


def pick(session):
    if session not in pickers:
        return False
    if os.path.exists(os.environ.get("MOCK_PORTAL_HOLD", "/nonexistent")):
        return True
    sender, request = pickers.pop(session)
    log("picker answered")
    finish(session, sender, request)
    return False


def finish(session, sender, request):
    nodes = os.environ.get("MOCK_PORTAL_NODES", "42,43").split(",")
    several = sessions[session]["options"].get("multiple")
    window = {"source_type": GLib.Variant("u", 2)}
    streams = [(int(node), window) for node in nodes[: None if several else 1]]
    results = {}
    if sessions[session]["remote"]:
        monitors = [(50, (0, 0), (1920, 1080)), (51, (1920, 0), (2560, 1440))]
        place = lambda at, size: {"position": GLib.Variant("(ii)", at), "size": GLib.Variant("(ii)", size)}
        streams = [(node, place(at, size)) for node, at, size in monitors]
        results["devices"] = GLib.Variant("u", 3)
    results["streams"] = GLib.Variant("a(ua{sv})", streams)
    if sessions[session]["options"].get("persist_mode"):
        token = f"token-{len(tokens)}-{time.monotonic_ns()}"
        tokens.add(token)
        results["restore_token"] = GLib.Variant("s", token)
    respond(sender, request, 0, results)


def on_call(_conn, sender, path, interface, method, args, invocation):
    kind, args = interface.rsplit(".", 1)[1], args.unpack()
    if kind == "Session":
        close_session(path)
        return invocation.return_value(None)
    if method.startswith("Notify"):
        log(method, *args[2:])
        return invocation.return_value(None)
    if method == "OpenPipeWireRemote":
        remote = socket.socket(socket.AF_UNIX)
        remote.connect(os.environ["XDG_RUNTIME_DIR"] + "/pipewire-0")
        fds = Gio.UnixFDList.new_from_array([remote.detach()])
        return invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), fds)
    options = args[-1]
    unique = sender[1:].replace(".", "_")
    request = f"{PATH}/request/{unique}/{options.get('handle_token', 'none')}"
    invocation.return_value(GLib.Variant("(o)", (request,)))
    if method == "CreateSession":
        session = f"{PATH}/session/{unique}/{options['session_handle_token']}"
        registration = conn.register_object(session, INFO["Session"], on_call, None, None)
        sessions[session] = {"sender": sender, "registration": registration, "options": {}, "remote": kind == "RemoteDesktop"}
        log("session created, open:", len(sessions))
        GLib.idle_add(respond, sender, request, 0, {"session_handle": GLib.Variant("s", session)})
    elif method == "SelectSources":
        sessions[args[0]]["options"] = options
        GLib.idle_add(respond, sender, request, 0, {})
    elif method == "Start":
        token = sessions[args[0]]["options"].get("restore_token")
        if token in tokens:
            tokens.remove(token)
            log("restored without picker")
            GLib.idle_add(finish, args[0], sender, request)
        else:
            pickers[args[0]] = (sender, request)
            log("picker opened, parent:", args[1] or "none")
            GLib.timeout_add(200, pick, args[0])
    else:
        log(method)
        GLib.idle_add(respond, sender, request, 0, {})


def on_property(_conn, _sender, _path, _interface, name):
    return GLib.Variant("u", {"version": 5}.get(name, 7))


def on_owner_changed(_conn, _sender, _path, _interface, _signal, args):
    name, _, new = args.unpack()
    if not new:
        for path in [p for p, s in sessions.items() if s["sender"] == name]:
            log("client left")
            close_session(path)


# By id: desktop file, class, process.
WINDOWS = {"{a1}": ("test.first", "first", 1001), "{b2}": ("", "test.second", 1002)}


def on_kwin(_conn, _sender, _path, _interface, method, args, invocation):
    if method == "Match":
        # Each window appears once for every action.
        found = [(f"{action}_{id}", id, "", 100, 1.0, {}) for id in WINDOWS for action in (0, 1)]
        return invocation.return_value(GLib.Variant("(a(sssida{sv}))", (found,)))
    file, name, process = WINDOWS[args.unpack()[0]]
    info = {"desktopFile": GLib.Variant("s", file), "resourceClass": GLib.Variant("s", name), "pid": GLib.Variant("i", process)}
    invocation.return_value(GLib.Variant("(a{sv})", (info,)))


conn = Gio.bus_get_sync(Gio.BusType.SESSION)
for name in ("ScreenCast", "RemoteDesktop", "Inhibit"):
    conn.register_object(PATH, INFO[name], on_call, on_property, None)
conn.signal_subscribe(
    "org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged", None, None, Gio.DBusSignalFlags.NONE, on_owner_changed
)
Gio.bus_own_name_on_connection(conn, "org.freedesktop.portal.Desktop", Gio.BusNameOwnerFlags.NONE, None, None)
conn.register_object("/WindowsRunner", INFO["krunner1"], on_kwin, None, None)
conn.register_object("/KWin", INFO["KWin"], on_kwin, None, None)
Gio.bus_own_name_on_connection(conn, "org.kde.KWin", Gio.BusNameOwnerFlags.NONE, None, None)
log("ready")
GLib.MainLoop().run()
