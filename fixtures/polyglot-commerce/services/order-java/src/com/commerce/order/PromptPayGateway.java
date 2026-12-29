package com.commerce.order;

import org.springframework.stereotype.Service;

@Service("promptPayGateway")
public class PromptPayGateway implements PaymentGateway {
    @Override
    public String providerName() {
        return "promptpay";
    }

    @Override
    public boolean authorize(String orderId, long amount) {
        return orderId != null && amount >= 100;
    }

    @Override
    public boolean capture(String orderId, long amount, String currency) {
        return "THB".equals(currency) && authorize(orderId, amount);
    }

    @Override
    public boolean refund(String orderId, long amount) {
        return orderId != null && amount > 0;
    }
}
