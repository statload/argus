import pg from 'pg';

let pool: pg.Pool | undefined;

function db(): pg.Pool {
  // The server cancels any statement after 300 ms: SQLSTATE 57014 (query_canceled).
  pool ??= new pg.Pool({ connectionString: process.env.APP_DATABASE_URL, max: 2, statement_timeout: 300 });
  return pool;
}

/**
 * A real dependency failure: three statements succeed, the fourth runs into the statement
 * timeout. Both a bind parameter (`listingId`) and an inline literal (`inline-lit-4417`) are in
 * the statements on purpose — the real run asserts that neither reaches Argus.
 */
export async function reserveOffer(listingId: string): Promise<string> {
  await db().query('CREATE TABLE IF NOT EXISTS p1_offers (id serial PRIMARY KEY, listing text NOT NULL, status text NOT NULL)');
  await db().query("INSERT INTO p1_offers (listing, status) VALUES ($1, 'inline-lit-4417')", [listingId]);
  const held = await db().query("SELECT id, status FROM p1_offers WHERE listing = $1 AND status = 'inline-lit-4417' ORDER BY id LIMIT 5", [listingId]);
  await db().query('SELECT pg_sleep($1), id FROM p1_offers WHERE listing = $2 AND id = $3', [2, listingId, held.rows[0].id]);
  return 'reserved';
}
