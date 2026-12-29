package com.commerce.order;

public final class TopicNames {
    public static final String ORDER_CREATED = "orders.created.v1";
    public static final String ORDER_CANCELLED = "orders.cancelled.v1";
    public static final String ORDER_REFUNDED = "orders.refunded.v1";
    public static final String ORDER_RETURNED = "orders.returned.v1";
    public static final String PAYMENT_SETTLED = "payments.settled.v1";
    public static final String CDC_ORDERS = "cdc.orders.v1";

    private TopicNames() {}
}
