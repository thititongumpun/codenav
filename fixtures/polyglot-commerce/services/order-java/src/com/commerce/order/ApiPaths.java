package com.commerce.order;

public final class ApiPaths {
    public static final String ORDERS_BASE = "/api/v1/orders";
    public static final String ORDER_CREATE = ORDERS_BASE + "/create";
    public static final String ORDER_BY_ID = ORDERS_BASE + "/{id}";
    public static final String WEBHOOKS_STRIPE = "/api/v1/webhooks/stripe";
    public static final String LEDGER_BY_ORDER = "/api/v1/ledger/{order_id}";

    private ApiPaths() {}
}
