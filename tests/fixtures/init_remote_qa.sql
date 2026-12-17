-- Fixture de simulación de Base de Datos Remota (Dev/QA) para pruebas de LIB
-- Incluye: tablas con FKs, >250 filas para probar LIMIT 100 y Cache-Miss, vista y función/SP.

-- 1. Usuario de solo lectura (recomendado para LIB)
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'lib_readonly') THEN
        CREATE ROLE lib_readonly WITH LOGIN PASSWORD 'readonly_pass';
    END IF;
END
$$;

-- 2. Esquema relacional
CREATE TABLE countries (
    id SERIAL PRIMARY KEY,
    code VARCHAR(3) NOT NULL UNIQUE,
    name VARCHAR(100) NOT NULL
);

CREATE TABLE users (
    id SERIAL PRIMARY KEY,
    country_id INT NOT NULL REFERENCES countries(id),
    email VARCHAR(150) NOT NULL UNIQUE,
    full_name VARCHAR(120) NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT NOW()
);

CREATE TABLE categories (
    id SERIAL PRIMARY KEY,
    name VARCHAR(80) NOT NULL UNIQUE
);

CREATE TABLE products (
    id SERIAL PRIMARY KEY,
    category_id INT NOT NULL REFERENCES categories(id),
    sku VARCHAR(40) NOT NULL UNIQUE,
    name VARCHAR(120) NOT NULL,
    price NUMERIC(10, 2) NOT NULL
);

CREATE TABLE orders (
    id SERIAL PRIMARY KEY,
    user_id INT NOT NULL REFERENCES users(id),
    status VARCHAR(30) NOT NULL DEFAULT 'pending',
    total NUMERIC(12, 2) NOT NULL,
    created_at TIMESTAMP NOT NULL DEFAULT NOW()
);

CREATE TABLE order_items (
    id SERIAL PRIMARY KEY,
    order_id INT NOT NULL REFERENCES orders(id),
    product_id INT NOT NULL REFERENCES products(id),
    quantity INT NOT NULL,
    unit_price NUMERIC(10, 2) NOT NULL
);

-- 3. Vista y Función para probar sincronización de objetos DDL
CREATE VIEW v_user_order_totals AS
SELECT
    u.id AS user_id,
    u.email,
    COUNT(o.id) AS total_orders,
    COALESCE(SUM(o.total), 0) AS total_spent
FROM users u
LEFT JOIN orders o ON o.user_id = u.id
GROUP BY u.id, u.email;

CREATE OR REPLACE FUNCTION fn_get_order_count(p_user_id INT)
RETURNS INT AS $$
DECLARE
    v_count INT;
BEGIN
    SELECT COUNT(*) INTO v_count FROM orders WHERE user_id = p_user_id;
    RETURN v_count;
END;
$$ LANGUAGE plpgsql;

-- 4. Datos semilla masivos para pruebas de LIMIT e hidratación bajo demanda
INSERT INTO countries (code, name) VALUES
    ('CHL', 'Chile'),
    ('ARG', 'Argentina'),
    ('PER', 'Peru'),
    ('COL', 'Colombia'),
    ('MEX', 'Mexico');

INSERT INTO categories (name) VALUES
    ('Electronics'),
    ('Home'),
    ('Books'),
    ('Sports');

INSERT INTO users (country_id, email, full_name)
SELECT
    ((g - 1) % 5) + 1,
    'user' || g || '@example.com',
    'Usuario QA ' || g
FROM generate_series(1, 150) AS g;

INSERT INTO products (category_id, sku, name, price)
SELECT
    ((g - 1) % 4) + 1,
    'SKU-' || LPAD(g::TEXT, 4, '0'),
    'Producto ' || g,
    (10 + (g * 3.5))::NUMERIC(10, 2)
FROM generate_series(1, 60) AS g;

-- 250 órdenes: permite probar SELECT * (límite 100) y WHERE id = 220 (cache-miss + FK a users y countries)
INSERT INTO orders (user_id, status, total)
SELECT
    ((g - 1) % 150) + 1,
    CASE WHEN g % 3 = 0 THEN 'completed' WHEN g % 3 = 1 THEN 'pending' ELSE 'shipped' END,
    (50 + (g * 2.25))::NUMERIC(12, 2)
FROM generate_series(1, 250) AS g;

INSERT INTO order_items (order_id, product_id, quantity, unit_price)
SELECT
    g,
    ((g - 1) % 60) + 1,
    ((g - 1) % 4) + 1,
    (15 + (g % 30))::NUMERIC(10, 2)
FROM generate_series(1, 250) AS g;

-- 5. Permisos estrictos de solo lectura para lib_readonly
GRANT CONNECT ON DATABASE app_qa TO lib_readonly;
GRANT USAGE ON SCHEMA public TO lib_readonly;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO lib_readonly;
GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO lib_readonly;
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO lib_readonly;
