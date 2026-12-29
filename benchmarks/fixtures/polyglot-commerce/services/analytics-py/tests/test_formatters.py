from app.utils.formatters import format_minor_units, mask_token

# Distractor unit test containing topic-like and env-like fixture strings.
FAKE_TOPIC = "sample:orders.created.v1"
FAKE_ENV_DOC = "STRIPE_WEBHOOK_SECRET is not read in this unit test"


def test_format_minor_units() -> None:
    assert format_minor_units(1500, "THB") == "THB 15.00"


def test_mask_token() -> None:
    assert mask_token("whsec_demo1234").endswith("1234")
    assert "orders.created.v1" in FAKE_TOPIC
    assert "STRIPE_WEBHOOK_SECRET" in FAKE_ENV_DOC
