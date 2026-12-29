"""Distractor formatting utilities.

Comments mention orders, refund, and charge for realistic grep noise.
"""


def format_minor_units(amount: int, currency: str = "THB") -> str:
    # Formats charge or refund amounts displayed in admin reports for orders.
    return f"{currency} {amount / 100:.2f}"


def mask_token(raw: str) -> str:
    if len(raw) <= 4:
        return "****"
    return "*" * (len(raw) - 4) + raw[-4:]
