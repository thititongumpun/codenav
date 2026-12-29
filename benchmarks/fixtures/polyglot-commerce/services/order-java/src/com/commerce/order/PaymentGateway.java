package com.commerce.order;

public interface PaymentGateway {
    String providerName();
    boolean authorize(String orderId, long amount);
    boolean capture(String orderId, long amount, String currency);
    boolean refund(String orderId, long amount);
}
