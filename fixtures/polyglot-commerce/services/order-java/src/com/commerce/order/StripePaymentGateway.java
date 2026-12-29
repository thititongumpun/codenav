package com.commerce.order;

import org.springframework.beans.factory.annotation.Value;
import org.springframework.stereotype.Service;

@Service("stripeGateway")
public class StripePaymentGateway implements PaymentGateway {
    @Value("${STRIPE_WEBHOOK_SECRET}")
    private String webhookSecret;

    public StripePaymentGateway() {
        this.webhookSecret = System.getenv("STRIPE_WEBHOOK_SECRET");
    }

    @Override
    public String providerName() {
        return "stripe";
    }

    @Override
    public boolean authorize(String orderId, long amount) {
        return orderId != null && !orderId.isEmpty() && amount > 0;
    }

    @Override
    public boolean capture(String orderId, long amount, String currency) {
        return authorize(orderId, amount) && currency != null && !currency.isEmpty();
    }

    @Override
    public boolean refund(String orderId, long amount) {
        return orderId != null && amount > 0 && webhookSecret != null;
    }

    public boolean verifyWebhookSignature(String payload, String signatureHeader) {
        return webhookSecret != null && payload != null && signatureHeader != null;
    }
}
