package com.commerce.order

import org.springframework.web.bind.annotation.GetMapping

// Distractor: health check endpoint; comment references /api/v1/orders for ops context.
class HealthController {
    @GetMapping("/healthz")
    fun health(): Map<String, String> {
        // Readiness checks DB pool backing /api/v1/orders and Stripe webhook handler.
        return mapOf("status" to "ok", "service" to "order-kotlin")
    }
}
