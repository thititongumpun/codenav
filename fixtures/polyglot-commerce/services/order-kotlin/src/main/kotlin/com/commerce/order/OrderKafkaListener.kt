package com.commerce.order

import org.springframework.kafka.annotation.KafkaListener

class OrderKafkaListener(private val notifier: OrderNotifier) {

    @KafkaListener(topics = ["\${app.topics.payment-settled}"], groupId = "order-kotlin-listener")
    fun onPaymentSettled(message: String) {
        notifier.notifyOrderEvent("payments.settled.v1", message)
    }

    @KafkaListener(topics = ["\${app.topics.order-created}"], groupId = "order-kotlin-projection")
    fun onOrderCreated(message: String) {
        notifier.notifyOrderEvent("orders.created.v1", message)
    }
}
