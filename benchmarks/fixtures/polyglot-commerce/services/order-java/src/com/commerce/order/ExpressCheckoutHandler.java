package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class ExpressCheckoutHandler {
    private final PaymentProcessor paymentProcessor;

    public ExpressCheckoutHandler(PaymentProcessor paymentProcessor) {
        this.paymentProcessor = paymentProcessor;
    }

    public String checkout(String orderId, long amount) {
        // Calls the 3-arg overload charge(String, long, String).
        return paymentProcessor.charge(orderId, amount, "USD");
    }
}
