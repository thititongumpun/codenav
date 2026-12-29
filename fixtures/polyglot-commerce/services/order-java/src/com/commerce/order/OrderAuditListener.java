package com.commerce.order;

import org.springframework.kafka.annotation.KafkaListener;
import org.springframework.stereotype.Service;

@Service
public class OrderAuditListener {
    @KafkaListener(
            topics = {TopicNames.ORDER_CREATED, TopicNames.ORDER_REFUNDED},
            groupId = "order-audit-java")
    public void onOrderEvent(String payload) {
        System.out.println("[AUDIT] event=" + payload);
    }

    @KafkaListener(
            topics = {TopicNames.PAYMENT_SETTLED},
            groupId = "order-settlement-audit")
    public void onPaymentSettled(String payload) {
        System.out.println("[AUDIT] settled=" + payload);
    }
}
