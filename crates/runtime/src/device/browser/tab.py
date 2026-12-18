"""One AT-SPI query for the selected browser, excluding page contents."""
from collections import deque
import json
import os
import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi

names = {
    "Chrome": {"google chrome", "google-chrome", "chrome"},
    "Edge": {"microsoft edge", "microsoft-edge", "msedge"},
    "Brave": {"brave browser", "brave-browser", "brave"},
    "Firefox": {"firefox", "mozilla firefox", "firefox-esr"},
}[os.environ["TWINDESK_BROWSER"]]


def children(obj, limit):
    for i in range(min(obj.get_child_count(), limit)):
        child = obj.get_child_at_index(i)
        if child:
            yield child


def selected():
    for app in children(Atspi.get_desktop(0), 256):
        if (app.get_name() or "").casefold() not in names:
            continue
        for frame in children(app, 32):
            if frame.get_role() == Atspi.Role.FRAME and frame.get_state_set().contains(Atspi.StateType.SHOWING):
                return frame
    raise SystemExit(1)


queue = deque([(selected(), 0, False)])
for seen in range(500):
    if not queue:
        break
    obj, depth, toolbar = queue.popleft()
    role = obj.get_role()
    if role in (Atspi.Role.DOCUMENT_WEB, Atspi.Role.DOCUMENT_FRAME, Atspi.Role.PASSWORD_TEXT):
        continue
    if role == Atspi.Role.ENTRY:
        states = obj.get_state_set()
        if toolbar and states.contains(Atspi.StateType.SHOWING) and not states.contains(Atspi.StateType.FOCUSED):
            count = Atspi.Text.get_character_count(obj)
            if 0 < count <= 2048:
                print(json.dumps(Atspi.Text.get_text(obj, 0, count)))
                raise SystemExit(0)
        continue
    if depth < 14:
        for child in children(obj, 500 - seen - len(queue)):
            queue.append((child, depth + 1, toolbar or role == Atspi.Role.TOOL_BAR))
raise SystemExit(1)
