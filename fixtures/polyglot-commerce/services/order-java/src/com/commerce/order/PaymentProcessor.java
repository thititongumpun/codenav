package com.commerce.order;

import org.springframework.stereotype.Service;

@Service
public class PaymentProcessor {
    private final PaymentGateway gateway;

    public PaymentProcessor(PaymentGateway gateway) {
        this.gateway = gateway;
    }

    // 2-arg overload: pre-authorizes in default currency without capture currency code.
    public String charge(String orderId, long amount) {
        boolean ok = gateway.authorize(orderId, amount);
        return ok ? "AUTH-" + gateway.providerName() + "-" + orderId : "DECLINED";
    }

    // 3-arg overload: captures immediately with explicit ISO currency code.
    public String charge(String orderId, long amount, String currency) {
        boolean ok = gateway.capture(orderId, amount, currency);
        return ok ? "CAP-" + currency + "-" + gateway.providerName() + "-" + orderId : "DECLINED";
    }

    public boolean refund(String orderId, long amount) {
        return gateway.refund(orderId, amount);
    }
}
