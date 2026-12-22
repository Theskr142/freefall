"""Return in the address bar of Chrome and Edge opens the page in every language, without a question."""

import pytest

from freefall.safety.gate import ADDRESS_BAR_NAMES, return_may_send


@pytest.mark.parametrize(
    "name",
    [
        "Address and search bar",
        "Adress- und Suchleiste",
        "Barre d’adresse et de recherche",  # Edge
        "Barre d'adresse et de recherche",  # Chrome
        "Dirección y barra de búsqueda",
        "Barra de pesquisa e endereços",
        "כתובת ושורת חיפוש",
        "שורת חיפוש וכתובות אתרים",
        "شريط العنوان والبحث",
        "Адресная строка и панель поиска",
        "アドレスと検索バー",
        "주소 표시줄 및 검색 창",
        "地址和搜索栏",
        "網址與搜尋列",
    ],
)
@pytest.mark.parametrize("role", ["field", "combobox", "AXTextField"])
def test_return_in_the_address_bar_does_not_ask(name, role):
    assert not return_may_send({"role": role, "title": name})


@pytest.mark.parametrize(
    "name",
    [
        "Search notes",
        "Email address",
        "E-Mail-Adresse",
        "Adress- und Suchleiste durchsuchen",  # more words behind it
        "כתובת",
        "地址",
        "Dirección de envío",
        "Lieferadresse",
    ],
)
def test_a_field_with_another_name_still_asks(name):
    assert return_may_send({"role": "field", "title": name})


def test_a_text_area_with_the_name_still_asks():
    assert return_may_send({"role": "AXTextArea", "title": "Adress- und Suchleiste"})


def test_the_names_are_written_as_they_are_compared():
    assert all(n == n.strip().lower() and "’" not in n for n in ADDRESS_BAR_NAMES)
