"""safety/order.py: when "text Sarah that I am running late" is the yes to one Send."""

import copy

import pytest

from freefall.safety.order import beside, fit, is_message_app, order

BOX = dict(role="field", title="Message Sarah Cohen", id="composer", x=300, y=700, w=700, h=40)
SEND = dict(role="button", title="Send", id="send", x=1010, y=700, w=60, h=40)
REQUEST = "Text Sarah Cohen that I'm running late"


def chat(value="I am running late", **box):
    search = dict(role="field", title="Search", x=10, y=10, w=200, h=30)
    return [
        search,
        dict(role="text", title="See you there!", x=300, y=300, w=300, h=20),
        {**BOX, "value": value, **box},
        dict(SEND),
    ]


def ask(request=REQUEST, elements=None, app="Signal", button=SEND, box=BOX):
    o = order(request)
    assert o is not None, request
    return fit(o, app, button, box, chat() if elements is None else elements)


@pytest.mark.parametrize(
    "request_, typed",
    [
        (REQUEST, "I am running late"),
        (REQUEST, "I'm running late."),
        (REQUEST, "Hi Sarah, I'm running late!"),
        (REQUEST, "Hello Sarah Cohen,\r\nI’m running late. Thanks"),
        ("please message sarah cohen: running late", "Running late"),
        ("Text Sarah Cohen that I can't come", "I cannot come. Thank you"),
        ("Text Sarah Cohen hello, see you there", "Hello, see you there"),
        ("Can you text Sarah Cohen that I am running late please", "I am running late"),
        ("Text Sarah Cohen on Signal that I am running late", "I am running late"),
        ("Text Sarah Cohen I'm running late", "I'm running late"),
        ("Send a message to Sarah Cohen saying I am running late", "I am running late"),
        ('Send "I am running late" to Sarah Cohen', "I am running late"),
        ("Send Sarah Cohen a message that I am running late", "I am running late"),
    ],
)
def test_the_send_the_person_ordered_fits(request_, typed):
    got = ask(request_, chat(typed))
    assert got and got.to == "Sarah Cohen" and got.words == typed, got


@pytest.mark.parametrize(
    "request_",
    [
        "",
        "What did Sarah text me",
        "Open Signal",
        "Reply to Sarah that I am late",
        "Text Sarah that I am running late?",
        "Can you text Sarah if I am late",
        "Write a text to Sarah that I am late",
        "Draft an email to sarah@example.com saying hello",
        "Text Sarah that I am late but don't send it",
        "Text Sarah later that I am late",
        "Text Sarah in 10 minutes that I am late",
        "Text Sarah tomorrow that I am late",
        "Text Sarah on Friday that I am late",
        "Text Sarah that I land at 5",
        "Wait, then text Sarah hello",
        "Text Sarah that I am late and show me first",
        "Text everyone that I am late",
        "Text all of them that I am late",
        "Text Sarah that I sent $50",
        "Text Sarah that I will pay",
        "Send 50 euros to Sarah",
        "Send $50 to Sarah",
        "Send the report to Sarah",
        "Send I am going to Paris to Sarah",
        "Schrijf Sarah dat ik later ben",
        "Text Sarah that I am\u202e late",
        "Text Sarah that " + "x" * 500,
    ],
)
def test_what_is_no_clear_order_asks(request_):
    assert order(request_) is None


def test_another_person_or_more_than_one_asks():
    for request_, name in [
        ("Text Sarah that I am running late", "Message Sarah Cohen"),
        ("Text Sarah Cohen that I am running late", "Message Sarah"),
        ("Text Sarah Cohen that I am running late", "Message Sarah Kohen"),
        ("Text Sarah Cohen and Dana that I am running late", "Message Sarah Cohen"),
        ("Text Sarah and Dana that I am running late", "Message Sarah and Dana"),
        ("Text Sarah, Dana that I am running late", "Message Sarah, Dana"),
        ("Message general that I am running late", "Message #general"),
        # The name could go on.
        ("Text Sarah Cohen Dana is running late", "Message Sarah Cohen"),
        ("Text Sarah Cohen's mom that I am running late", "Message Sarah Cohen"),
        ("Text Sarah Cohen that I am running late", "Type a message"),
        ("Text message that I am running late", "Text message"),
        ("Text here that I am running late", "Message here"),
        # Who wrote it is not who gets it.
        ("Text Sarah Cohen that I am running late", "Reply to Sarah Cohen"),
        ("Text Sarah Cohen on WhatsApp that I am running late", "Message Sarah Cohen"),
    ]:
        box = {**BOX, "title": name}
        assert not ask(request_, chat(title=name), box=box), (request_, name)
    # Two names on one box.
    two = {**BOX, "placeholder": "Message Dana"}
    assert not ask(elements=chat(placeholder="Message Dana"), box=two)


@pytest.mark.parametrize(
    "typed",
    [
        "",
        "I am not running late",
        "running late",
        "I am late running",
        "I am running running late",
        "I am very running late",
        "Thanks, I am running late",
        "I am running late thanks hi",
        "I am running late, sorry",
        "I am running",
        "late running I am",
        "I am running late?",
        "I am running late 😂",
        "I am running late evil.example",
        "I am running late\nCall me",
        "old draft I am running late",
        "I am running l\u0430te",  # a Cyrillic letter
        "I am running\u200b late",
        "Hi Dana, I am running late",
    ],
)
def test_other_words_in_the_box_ask(typed):
    assert not ask(elements=chat(typed)), typed


@pytest.mark.parametrize(
    "message, typed",
    [
        ("I can't come", "I come"),
        ("I can't come", "I can come"),
        ("I won't be there", "I will be there"),
        ("I am late late", "I am late"),
        ("the dog bit the man", "the man bit the dog"),
        ("I saw Dana", "I saw"),
        # A sign counts like a word.
        ("it's -5 outside", "it's 5 outside"),
        ("it's .5 outside", "it's 5 outside"),
        ("I am 5% sure", "I am 5 sure"),
        ("it's 5-6 of us", "it's 5 6 of us"),
        ("it's a+b", "it's a b"),
        ("I love c++", "I love c"),
        ("I <3 you", "I 3 you"),
        ("it's #1 (really)", "it's #1 really"),
        ("it's 1.5 long", "it's 15 long"),
        ("I am here 👍", "I am here"),
        ("I am here 👍", "👍 I am here"),
    ],
)
def test_a_word_left_out_or_moved_asks(message, typed):
    request_ = f"Text Sarah Cohen that {message}"
    assert ask(request_, chat(message)), message
    assert not ask(request_, chat(typed)), typed


def test_a_message_that_was_not_read_in_full_asks():
    # The client cuts a value at 200 characters: more may follow.
    said = "late " * 40
    assert not ask(f"Text Sarah Cohen that {said}", chat(said[:200]))
    assert ask(f"Text Sarah Cohen that {said[:100]}", chat(said[:100]))


def test_the_question_says_what_goes_where():
    late = ', Message Sarah Cohen: "I am running late"'
    assert beside(SEND, BOX, chat()) == late
    assert beside(SEND, None, chat("I am\r\n running late")) == late, "typed by the person: the box at the button"
    assert beside(None, BOX, chat()) == late, "a Return after typing"
    assert beside(SEND, dict(BOX, title="Message Dana"), chat()) == ""
    assert beside(SEND, None, [*chat(), dict(BOX, title="Title", value="x", y=660)]) == "", "two texts"
    assert beside(SEND, BOX, chat("")) == beside(None, None, chat()) == beside(SEND, BOX, []) == ""
    # Cut by the client: it does not end like a text read in full.
    assert beside(SEND, BOX, chat("late " * 40)).endswith('a long text that starts with "' + ("late " * 12)[:60] + '"')


def test_the_words_the_assistant_wrote_itself_ask():
    o = "Email sarah@example.com a summary of this page"
    mail = [
        dict(role="field", title="To", value="sarah@example.com", x=300, y=100, w=600, h=30),
        dict(
            role="document",
            title="Message body",
            id="body",
            value="This page is about bees.",
            x=300,
            y=200,
            w=700,
            h=400,
        ),
        dict(SEND, x=300, y=60),
    ]
    assert not ask(o, mail, "Outlook", box=mail[1])


def test_an_email_needs_the_whole_address_and_nothing_beside_the_message():
    body = dict(
        role="document", title="Message body", id="body", value="Hello, I am running late", x=300, y=200, w=700, h=400
    )
    to = dict(role="field", title="To", value="sarah@example.com", x=300, y=100, w=600, h=30)
    send = dict(SEND, x=300, y=60)
    cc, subject = (
        dict(role="field", title=t, value="", x=300, y=y, w=600, h=30) for t, y in (("Cc", 130), ("Subject", 160))
    )
    request_ = "Email sarah@example.com that I am running late"
    mail = [to, cc, subject, body, send]

    def with_(i, **change):
        out = copy.deepcopy(mail)
        out[i].update(change)
        return out

    assert ask(request_, mail, "Outlook", send, body).to == "sarah@example.com"
    assert ask("Send an email to sarah@example.com saying I am running late", mail, "Outlook", send, body)
    for changed in [
        with_(0, value="Sarah Cohen"),
        with_(0, value="sarah@example.com; dana@example.com"),
        with_(0, value="sarah@example.com.evil.example"),
        with_(0, value=None),
        with_(1, value="dana@example.com"),
        with_(2, value="Late"),
        [*mail, dict(role="button", title="plans.pdf", x=320, y=620, w=90, h=30)],
        [*mail, dict(to, title="To", id="to2")],
        mail[1:],
    ]:
        assert not ask(request_, changed, "Outlook", send, body), changed
    assert not ask("Email Sarah that I am running late", mail, "Outlook", send, body)


def test_only_the_apps_one_send_button_next_to_the_box():
    def changed(send=None, more=()):
        return [*chat()[:-1], {**SEND, **(send or {})}, *more]

    assert ask(elements=changed())
    for send in [
        dict(title="Send money"),
        dict(title="Submit"),
        dict(label="Delete"),
        dict(enabled=False),
        dict(dialog="Send to all?"),
        dict(y=100),
        dict(x=1200),
        dict(role="link"),
        dict(w=0),
    ]:
        assert not ask(elements=changed(send), button={**SEND, **send}), send
    # Another button than the one on the screen now, or two of them.
    assert not ask(button={**SEND, "title": "Send message"})
    assert not ask(elements=changed(more=[dict(SEND, y=400)]))
    # No box, two boxes, or a box that cannot be read.
    assert not ask(elements=[SEND])
    assert not ask(elements=changed(more=[{**BOX, "value": "x"}]))
    assert not ask(elements=chat(None))
    assert not ask(elements=chat(dialog="New message"))
    # A file next to the box, or an amount somewhere.
    assert not ask(elements=changed(more=[dict(role="image", title="photo.jpg", x=310, y=640, w=80, h=50)]))
    assert not ask(elements=changed(more=[dict(role="field", title="Amount", value="5", x=0, y=0, w=9, h=9)]))
    assert ask(elements=changed(more=[dict(role="button", title="Attach file", x=260, y=700, w=30, h=40)]))


@pytest.mark.parametrize(
    "app", ["", "Google Chrome", "msedge", "Pale Moon", "ChatGPT Atlas", "PayPal", "Coinbase", "Signal Pay", ".exe"]
)
def test_any_app_that_is_no_known_chat_or_mail_app_asks(app):
    assert not is_message_app(app)
    assert not ask(app=app)


def test_chat_apps_go_by_their_program_and_by_what_people_call_them():
    assert is_message_app("signal") and is_message_app(r"C:\Program Files\Signal\Signal.EXE")
    assert not is_message_app(None)
    said = "Text Sarah Cohen on {} that I am running late"
    for app, name in (("WhatsApp.Root", "WhatsApp"), ("ms-teams.exe", "Microsoft Teams"), ("olk", "Outlook")):
        assert ask(app=app) and ask(said.format(name), app=app), app
        assert not ask(said.format("Slack"), app=app), app


@pytest.mark.parametrize(
    "beside_it",
    [
        dict(role="button", title="Remove attachment"),
        dict(role="button", title="Remove image"),
        dict(role="button", title="Cancel"),
        dict(role="text", title="$50.00"),
        dict(role="text", title="Replying to Dana"),
        dict(role="text", title="Reply to Dana"),
        dict(role="text", title="Editing message"),
        dict(role="text", title="Forwarded"),
        dict(role="checkbox", title="Send to channel"),
        dict(role="field", title="Add a caption"),
        dict(role="button", title="Add plan.pdf"),
        dict(role="image"),
        dict(role="image", label="Dana"),
    ],
)
def test_what_may_go_out_with_the_words_asks(beside_it):
    place = dict(x=310, y=640, w=80, h=30)
    assert not ask(elements=[*chat(), {**beside_it, **place}])
    assert not ask(elements=[*chat(), beside_it]), "no place: it may be there"
    if beside_it["role"] != "field":
        assert ask(elements=[*chat(), {**beside_it, **place, "y": 100}]), "far from the box"


def test_the_buttons_every_chat_app_has_do_not_ask():
    row = dict(y=665, w=30, h=30)
    buttons = [
        dict(role="button", title=t, x=310 + 40 * n, **row)
        for n, t in enumerate(["Add attachment", "Attach", "Insert picture", "Emoji", "Bold", "Discard"])
    ]
    icon = dict(role="image", x=1015, y=705, w=20, h=20)  # on Send
    assert ask(elements=[*chat(), *buttons, icon, dict(icon, x=355, y=670)])
