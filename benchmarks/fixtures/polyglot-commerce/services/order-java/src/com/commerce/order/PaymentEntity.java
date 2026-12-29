package com.commerce.order;

import jakarta.persistence.Entity;
import jakarta.persistence.Id;
import jakarta.persistence.Table;

@Entity
@Table(name = "payments", schema = "public")
public class PaymentEntity {
    @Id
    private String paymentId;
    private String orderId;
    private long amount;
    private String currency;
    private String provider;
    private String state;

    public PaymentEntity(String paymentId, String orderId, long amount, String currency, String provider, String state) {
        this.paymentId = paymentId;
        this.orderId = orderId;
        this.amount = amount;
        this.currency = currency;
        this.provider = provider;
        this.state = state;
    }

    public String getPaymentId() { return paymentId; }
    public String getOrderId() { return orderId; }
    public long getAmount() { return amount; }
    public String getCurrency() { return currency; }
    public String getProvider() { return provider; }
    public String getState() { return state; }
}
