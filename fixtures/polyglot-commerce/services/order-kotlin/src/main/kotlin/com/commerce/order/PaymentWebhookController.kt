package com.commerce.order

import org.springframework.beans.factory.annotation.Value
import org.springframework.web.bind.annotation.PostMapping

class PaymentWebhookController(
    @Value("\${STRIPE_WEBHOOK_SECRET}")
    private val stripeWebhookSecret: String,
    private val stripeGateway: StripePaymentGateway,
) {
    @PostMapping("/api/v1/webhooks/stripe")
    fun handleStripeWebhook(payload: String, stripeSignature: String): Map<String, Any> {
        val configured = stripeWebhookSecret.isNotBlank()
        val verified = configured && stripeGateway.verifyWebhookSignature(payload, stripeSignature)
        return mapOf("accepted" to verified, "provider" to "stripe")
    }
}
