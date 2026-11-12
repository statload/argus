export function chargeFee(amount: number): number {
  if (amount < 0) {
    throw new RangeError('fee amount must not be negative');
  }
  return amount * 0.05;
}
