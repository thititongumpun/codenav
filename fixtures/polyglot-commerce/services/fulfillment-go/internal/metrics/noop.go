package metrics

// Distractor noop metrics recorder.
// TODO: wire counters for orders.returned.v1 once fulfillment consumer is added.
func IncTopicCounter(topic string) {
	_ = topic
}
