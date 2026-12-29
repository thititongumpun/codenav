package com.commerce.order;

import jakarta.persistence.Entity;
import jakarta.persistence.Id;
import jakarta.persistence.Table;

@Entity
@Table(name = "orders", schema = "public")
public class OrderEntity {
    @Id
    private String id;
    private String customerId;
    private long totalAmount;
    private String currency;
    private String status;

    public OrderEntity(String id, String customerId, long totalAmount, String currency, String status) {
        this.id = id;
        this.customerId = customerId;
        this.totalAmount = totalAmount;
        this.currency = currency;
        this.status = status;
    }

    public String getId() { return id; }
    public String getCustomerId() { return customerId; }
    public long getTotalAmount() { return totalAmount; }
    public String getCurrency() { return currency; }
    public String getStatus() { return status; }
}
