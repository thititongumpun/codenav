package com.commerce.order

import org.springframework.web.bind.annotation.GetMapping
import org.springframework.web.bind.annotation.PostMapping
import org.springframework.web.bind.annotation.RequestMapping

data class CreateOrderPayload(val customerId: String, val amount: Long, val currency: String)
data class ReasonPayload(val reason: String)
data class RefundPayload(val amount: Long)

@RequestMapping("/api/v1/orders")
class OrderController(private val orderService: OrderService) {

    @PostMapping("/create")
    fun createOrder(payload: CreateOrderPayload, actorRole: String): OrderResponse {
        val entity = orderService.createOrder(
            "ord-generated",
            payload.customerId,
            payload.amount,
            payload.currency,
            actorRole,
        )
        return OrderResponse.fromEntity(entity)
    }

    @PostMapping("/{id}/cancel")
    fun cancelOrder(id: String, payload: ReasonPayload, actorRole: String): Map<String, String> {
        val status = orderService.cancelOrder(id, payload.reason, actorRole)
        return mapOf("orderId" to id, "status" to status)
    }

    @PostMapping("/{id}/refund")
    fun refundOrder(id: String, payload: RefundPayload, actorRole: String): Map<String, Any> {
        val refunded = orderService.refundOrder(id, payload.amount, actorRole)
        return mapOf("orderId" to id, "refunded" to refunded)
    }

    @PostMapping("/{id}/return")
    fun returnOrder(id: String, payload: ReasonPayload, actorRole: String): Map<String, String> {
        val status = orderService.returnOrder(id, payload.reason, actorRole)
        return mapOf("orderId" to id, "status" to status)
    }

    @GetMapping("/{id}")
    fun getOrder(id: String): OrderResponse {
        return OrderResponse(id = id, status = "CREATED", totalAmount = 1500L, currency = "THB")
    }
}
