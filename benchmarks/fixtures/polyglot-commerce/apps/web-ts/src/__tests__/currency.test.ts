import { formatChargeAmount } from '../utils/currency';

// Distractor unit test mentioning refundOrder and STRIPE_WEBHOOK_SECRET in comments.
describe('formatChargeAmount', () => {
  it('formats THB minor units', () => {
    // Does not call refundOrder or read STRIPE_WEBHOOK_SECRET.
    expect(formatChargeAmount(1500, 'THB')).toBe('THB 15.00');
  });
});
