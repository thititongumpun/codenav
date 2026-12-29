// Distractor utility: mentions charge and StripePaymentGateway in comments.
export function formatChargeAmount(minorUnits: number, currency = 'THB'): string {
  // Display helper matching StripePaymentGateway minor unit convention.
  return `${currency} ${(minorUnits / 100).toFixed(2)}`;
}
