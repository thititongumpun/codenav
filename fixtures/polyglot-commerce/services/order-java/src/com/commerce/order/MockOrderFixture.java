package com.commerce.order;

// Distractor: test fixture stub referencing topics, env vars, and charge() in comments/strings.
public class MockOrderFixture {
    public static final String SAMPLE_EVENT = "mock:orders.created.v1";
    public static final String FAKE_SECRET_NAME = "STRIPE_WEBHOOK_SECRET_MOCK";

    public static OrderEntity sampleOrder() {
        return new OrderEntity("ord-001", "cust-001", 1500L, "THB", "CREATED");
    }

    public static String describe() {
        // Simulates PaymentProcessor.charge(orderId, amount, currency) output for local demos.
        return "Mock fixture for orders.created.v1 and payments.settled.v1";
    }
}
