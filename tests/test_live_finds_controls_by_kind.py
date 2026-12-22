"""Live finds a control when the model says what it is: "Reload button",
"search field". The Mac app calls a button AXButton, the Windows and Linux
clients call it "button". Offline: no window and no model."""

import asyncio
import re
from io import BytesIO
from pathlib import Path

import pytest
from PIL import Image

from freefall.config import Config
from freefall.live import match_ax
from freefall.live.resolve import SHORT_ROLES
from freefall.server.session import Session
from freefall.types import Frame

MAC = SHORT_ROLES | {"document": "AXWebArea", "terminal": "AXWebArea"}
# (role, name, x, y, w, h) as the Windows client lists a small window: controls
# from top to bottom, then text and pictures.
WINDOW = [
    ("document", "Search tips", 0, 0, 1280, 830),  # the page itself
    ("button", "Minimize", 1100, 10, 40, 20),
    ("button", "Close", 1220, 10, 40, 20),
    ("button", "Reload", 40, 40, 60, 24),
    ("field", "Search", 300, 40, 240, 24),
    ("menuitem", "View", 40, 80, 60, 20),
    ("tab", "Notes", 40, 120, 80, 24),
    ("checkbox", "Show done", 40, 160, 120, 20),
    ("radio", "Weekly", 40, 180, 120, 20),
    ("link", "Help", 40, 200, 60, 20),
    ("combobox", "Font", 40, 240, 120, 24),
    ("slider", "Volume", 40, 260, 120, 20),
    ("row", "Shopping", 40, 280, 400, 24),
    ("row", "Button settings", 40, 310, 400, 24),
    ("cell", "Total", 40, 340, 100, 24),
    ("text", "Reload to see what changed", 300, 700, 300, 20),
    ("image", "Logo", 700, 700, 60, 60),
]


def rows(mac=False):
    return [
        dict(n=n, role=MAC[role] if mac else role, title=title, x=x, y=y, w=w, h=h)
        for n, (role, title, x, y, w, h) in enumerate(WINDOW, 1)
    ]


def named(said, mac=False):
    found = match_ax(said, rows(mac))
    return found and found[0]["title"]


@pytest.mark.parametrize("mac", [False, True], ids=["short names", "mac"])
@pytest.mark.parametrize(
    "said, wanted",
    [
        ("Reload button", "Reload"),
        ("the search field", "Search"),
        ("search box", "Search"),
        ("View menu", "View"),
        ("View menu item", "View"),
        ("Notes tab", "Notes"),
        ("Show done checkbox", "Show done"),
        ("Show done check box", "Show done"),
        ("Weekly radio button", "Weekly"),
        ("Help link", "Help"),
        ("Font box", "Font"),
        ("Font combo box", "Font"),
        ("Volume", "Volume"),
        ("Shopping row", "Shopping"),
        ("Total cell", "Total"),
        ("Logo image", "Logo"),
        ("Button settings", "Button settings"),  # the word is part of its name
        ("Reload", "Reload"),
        ("Print button", None),
        ("Address field", None),
    ],
)
def test_a_control_is_found_by_its_name_and_kind(said, wanted, mac):
    assert named(said, mac) == wanted


def pressed(said, *titles, role="button"):
    """What a request finds among controls of one kind, from top to bottom."""
    found = match_ax(said, [dict(role=role, title=t, x=20, y=40 * i, w=80, h=20) for i, t in enumerate(titles)])
    return found and found[0]["title"]


@pytest.mark.parametrize("role", ["button", "AXButton"])
@pytest.mark.parametrize(
    "said, titles, wanted",
    [
        ("Save button", ["Save As", "Save"], "Save"),
        ("Save", ["Save As", "Save"], "Save"),
        ("Save As button", ["Save", "Save As"], "Save As"),
        ("Отправить button", ["Закрыть", "Отправить"], "Отправить"),
        ("Отправить button", ["Закрыть"], None),
        ("发送 button", ["关闭", "发送"], "发送"),
        ("发送 button", ["关闭"], None),
        ("Invoice 123 button", ["Invoice 1234", "Invoice 123"], "Invoice 123"),
        ("Invoice 123 button", ["Invoice 1234"], None),
        ("+ button", ["Close", "+"], "+"),
        ("C++ button", ["C#", "C++"], "C++"),
        ("Menu button", ["Close", "Menu"], "Menu"),
        ("Search button", ["Close"], None),
    ],
)
def test_the_button_that_was_named_is_pressed(said, titles, wanted, role):
    assert pressed(said, *titles, role=role) == wanted


@pytest.mark.parametrize(
    "said",
    [
        "Close dialog",
        "Close dialog button",
        "Close button in the dialog",
        "Close popup",
        "Close settings",
        "Close menu",
        "the close tab button",
        "Closet button",
    ],
)
def test_something_else_to_close_is_not_the_window(said):
    """Every word has to be in the name or say the kind on Windows and Linux."""
    assert named(said) is None and pressed(said, "Minimize", "Close") is None
    assert pressed(said, "Close", said) == said  # there is one by that name
    assert pressed("Закрыть диалог", "Закрыть") is None


def test_of_two_that_fit_as_well_none_is_pressed():
    """A page can have its own Close, and every row its own Delete. On Windows
    and Linux the next step looks which one is meant."""
    for name in ("Close", "Delete"):
        assert pressed(f"{name} button", name, "Reload", name) is None
        assert pressed(f"{name} button", "Reload", name) == name
        assert pressed(f"{name} button", name, name, role="AXButton") == name  # the higher one, as before
    window = dict(role="button", title="Close", x=1220, y=10, w=40, h=20)
    dialog = dict(window, x=600, y=300, layer="dialog")
    assert match_ax("Close button", [window, dialog])[0] is dialog  # it is on top
    assert match_ax("second Close button", [window, dialog])[0] is dialog


@pytest.mark.parametrize("mac", [False, True], ids=["short names", "mac"])
def test_a_button_called_close_tab_wins_over_a_tab(mac):
    rows = [("tab", "Closed", 10), ("button", "Close tab", 40), ("text", "Close tab", 70)]
    rows = [dict(role=MAC[r] if mac else r, title=t, x=20, y=y, w=80, h=20) for r, t, y in rows]
    for said in ("Close tab", "the close tab button"):
        assert match_ax(said, rows)[0] is rows[1]


def test_the_words_around_a_name_do_not_matter_on_the_mac():
    said = "the Save button in the toolbar"
    assert pressed(said, "Save As", "Save", role="AXButton") == "Save"
    assert pressed(said, "Save As", "Save") is None  # like "Close button in the dialog"


@pytest.mark.parametrize("mac", [False, True], ids=["short names", "mac"])
def test_whether_a_tab_is_open_is_no_part_of_its_name(mac):
    def row(role, title, value, y):
        return dict(role=MAC[role] if mac else role, title=title, value=value, x=20, y=y, w=80, h=20)

    tabs = [row("tab", "Inbox", "1", 10), row("checkbox", "Unread", "0", 40)]
    page = row("link", "Page 1", None, 300)
    assert match_ax("page 1", tabs) is None and match_ax("0", tabs) is None
    assert match_ax("page 1", [*tabs, page])[0] is page
    color = row("combobox", "Color", "Blue", 90)  # what a field shows still counts
    assert match_ax("blue", [*tabs, color])[0] is color


def test_a_kind_alone_never_presses_minimize_or_close():
    """The highest buttons of a window on Windows close it or make it go away.
    So a request without a name finds nothing there and the next step looks."""
    for said in ("the button", "Menu button", "+ button", "first button", "third button", "last button"):
        assert named(said) is None and pressed(said, "Close") is None
    assert named("the button", mac=True) == "Minimize"  # as before
    assert named("third button", mac=True) == "Reload"
    assert named("first link") == "Help"  # other kinds can be counted


def test_every_name_the_clients_send_is_known():
    source = Path(__file__).parents[1] / "clients" / "core" / "src" / "privacy.rs"
    lists = re.findall(r"const (?:CONTROLS|CONTENT): \[&str; \d+\] = \[(.*?)\];", source.read_text("utf-8"), re.S)
    names = set(re.findall(r'"(\w+)"', " ".join(lists)))
    assert len(lists) == 2 and names - set(SHORT_ROLES) == {"document", "terminal"}


class Pictures:
    """Stands in for the model that looks for a control on a screenshot."""

    name = "pictures"

    def __init__(self):
        self.asked = []

    async def locate(self, target, frame):
        self.asked.append(target)


async def click(line, finder, more=()):
    """One `act` call of the Live model against a Windows client."""
    s = Session(Config(provider="fake:scripted", decider="local", grounder="", live_provider="fake:fixture"))
    s.capabilities, s.platform, s.local = {"ax.query"}, "windows", False
    s.target_app, s.mode, s.consent, s.modes = "Notes", "background", True, {"dry-run", "background"}
    picture, sent = BytesIO(), []
    Image.new("RGB", (1280, 830), "white").save(picture, "JPEG")
    s.ring.push(Frame(picture.getvalue(), 1280, 830, s.clock.now()))

    async def request(key, kind, timeout, **data):
        if kind == "ax.query":
            return {"query_id": key, "app": "Notes", "elements": [*rows(), *more], "frame": [1280, 830]}

    async def live_act(lines, named=()):
        sent.extend(lines)
        return [f"{line} (ok)" for line in lines]

    async def emit(kind, **data):
        pass

    s.request, s.emit = request, emit
    await s.live_start()
    s.live_act, s.live.resolver.grounder = live_act, finder
    try:
        return await s.live.tool_act([line]), sent
    finally:
        await s.close()


def test_nothing_is_clicked_when_the_window_could_close():
    notice = dict(n=99, role="button", title="Close", x=600, y=600, w=60, h=24)  # in the page
    for said, more in (("Close dialog", []), ("Close button", [notice])):
        finder = Pictures()
        answer, sent = asyncio.run(click(f'click @"{said}"', finder, more))
        assert not answer["ok"] and sent == [] and finder.asked == [said]


def test_the_click_reaches_the_button_and_no_picture_is_sent():
    finder = Pictures()
    answer, sent = asyncio.run(click('click @"Reload button"', finder))
    assert answer["ok"] and sent == ["click 70 52"] and finder.asked == []


def picked(said, *names, role="AXButton"):
    """The name Live picks among these controls, listed from top to bottom."""
    shown = [dict(role=role, title=name, x=10, y=40 * i, w=80, h=24) for i, name in enumerate(names)]
    hit = match_ax(said, shown)
    return hit and hit[0]["title"]


@pytest.mark.parametrize("role", ["AXButton", "button", "AXMenuItem", "menuitem"])
@pytest.mark.parametrize(
    "said, shown, want",
    [
        ("Save", ["Don't Save", "Cancel", "Save All"], "Save All"),
        ("Save", ["Don’t Save", "Cancel"], None),
        ("accept", ["Continue without accepting", "Accept all"], "Accept all"),
        ("Allow", ["Don't Allow", "Allow Once"], "Allow Once"),
        ("replace", ["Do not replace", "Replace file"], "Replace file"),
        ("send", ["Undo send", "Send now"], "Send now"),
        ("notifications", ["No notifications", "Not now"], None),
        ("Speichern", ["Nicht speichern", "Abbrechen"], None),
        ("Enregistrer", ["Ne pas enregistrer", "Enregistrer tout"], "Enregistrer tout"),
        ("Guardar", ["No guardar", "Guardar todo"], "Guardar todo"),
        ("Salvar", ["Não salvar", "Cancelar"], None),
        ("保存", ["保存しない", "キャンセル"], None),
        # The other way round, and what has to go on working.
        ("don't save", ["Save the file", "Discard"], None),
        ("don't save", ["Save", "Don't Save", "Cancel"], "Don't Save"),
        ("continue without accepting", ["Accept all", "Continue without accepting"], "Continue without accepting"),
        ("undo", ["Redo", "Undo typing"], "Undo typing"),
        ("no", ["Yes", "No"], "No"),
        ("Save", ["Don't Save", "Cancel", "Save"], "Save"),
        ("Save", ["Save All", "Cancel"], "Save All"),
        ("invoice", ["Invoice No. 5"], "Invoice No. 5"),
        # "No," in front answers a question, and the rest says what it does.
        ("keep it", ["Yes, delete it", "No, keep it"], "No, keep it"),
        ("keep subscription", ["Yes, cancel subscription", "No, keep subscription"], "No, keep subscription"),
        ("no thanks", ["Yes please", "No, thanks"], "No, thanks"),
        ("delete", ["No, don't delete", "Cancel"], None),
        # The closest name says the opposite: then no half match either.
        ("keep subscription", ["Cancel subscription", "Don't cancel, keep subscription"], None),
        ("delete the photo", ["Delete", "Don't delete the photo"], None),
        ("discard changes", ["Save changes", "Don't save changes"], None),
        ("Francisco", ["San Diego", "San Francisco"], "San Francisco"),
        ("Enregistrer", ["Fermer sans enregistrer", "Annuler"], None),
        ("저장", ["저장하지 않음", "취소"], None),
        # A filler word can be the whole name.
        ("Open", ["Cancel", "Open"], "Open"),
        ("the Open button", ["Cancel", "Open"], "Open"),
        ("Open", ["Open", "Open"], None),
        ("Open", ["Open recent", "Cancel"], None),
    ],
)
def test_a_button_that_says_the_opposite_is_no_match(role, said, shown, want):
    assert picked(said, *shown, role=role) == want


@pytest.mark.parametrize("role", ["AXLink", "link", "AXRow", "row"])
def test_a_title_may_have_such_a_word(role):
    assert picked("country for old men", "No Country for Old Men", "Old maps", role=role) == "No Country for Old Men"
    assert picked("accept", "Continue without accepting", "Accept all", role=role) == "Accept all"
