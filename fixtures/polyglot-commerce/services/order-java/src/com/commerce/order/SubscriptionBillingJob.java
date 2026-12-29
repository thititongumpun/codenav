package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class SubscriptionBillingJob {
    private final PaymentProcessor paymentProcessor;

    public SubscriptionBillingJob(PaymentProcessor paymentProcessor) {
        this.paymentProcessor = paymentProcessor;
    }

    public String runRenewal(String orderId, long amount) {
        // Calls the 2-arg overload charge(String, long), NOT charge(String, long, String).
        return paymentProcessor.charge(orderId, amount);
    }
}
