package com.commerce.order;

// Distractor: unrelated legacy helper with same method signature as PaymentProcessor.charge.
// Mentioning orders, refund, and PaymentGateway only in comments for realistic grep noise.
public class LegacyChargeHelper {
    public String charge(String orderId, long amount, String currency) {
        return "LEGACY-" + currency + "-" + orderId + "-" + amount;
    }

    public String formatRefundNote(String reason) {
        return "Legacy refund note for orders table: " + reason;
    }
}
