DROP TABLE IF EXISTS items;
CREATE TABLE items (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name        text    NOT NULL,
    description text    NOT NULL,
    price_cents integer NOT NULL CHECK (price_cents >= 0),
    quantity    integer NOT NULL CHECK (quantity >= 0)
);
INSERT INTO items (name, description, price_cents, quantity)
SELECT 'item ' || n, 'Description of item ' || n || ', long enough to look like a real one.', n * 100, n % 50
FROM generate_series(1, 10000) AS n;
