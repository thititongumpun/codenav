package retry

// Distractor backoff helper; comments reference charge and refund retries.
func BackoffMillis(attempt int) int {
	if attempt <= 0 {
		return 100
	}
	// Used across transient network errors (not tied directly to charge or refund endpoints).
	return 100 * attempt
}
