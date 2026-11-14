import { checkCart, type Cart } from "./cart";

function checkout(cart: Cart): string {
  checkCart(cart);
  return "paid";
}

export function run(): void {
  try {
    checkout({ id: "C-7", items: 25 });
  } catch (err) {
    // Print the generated stack so the fixture records real minified coordinates.
    console.log(JSON.stringify({ name: (err as Error).name, message: (err as Error).message, stack: (err as Error).stack }));
  }
}

run();
