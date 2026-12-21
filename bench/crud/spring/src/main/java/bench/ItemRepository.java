package bench;

import java.util.List;
import java.util.Optional;
import org.springframework.jdbc.core.RowMapper;
import org.springframework.jdbc.core.simple.JdbcClient;
import org.springframework.stereotype.Repository;

@Repository
public class ItemRepository {
    private static final String COLUMNS = "id, name, description, price_cents, quantity";
    private static final RowMapper<Item> ITEM =
            (row, n) ->
                    new Item(
                            row.getLong(1),
                            row.getString(2),
                            row.getString(3),
                            row.getInt(4),
                            row.getInt(5));

    private final JdbcClient db;

    public ItemRepository(JdbcClient db) {
        this.db = db;
    }

    public Optional<Item> get(long id) {
        return db.sql("SELECT " + COLUMNS + " FROM items WHERE id = ?")
                .param(id)
                .query(ITEM)
                .optional();
    }

    public List<Item> list(long after, int limit) {
        return db.sql("SELECT " + COLUMNS + " FROM items WHERE id > ? ORDER BY id LIMIT ?")
                .param(after)
                .param(limit)
                .query(ITEM)
                .list();
    }

    public Item create(ItemIn in) {
        return db.sql(
                        "INSERT INTO items (name, description, price_cents, quantity)"
                                + " VALUES (?, ?, ?, ?) RETURNING "
                                + COLUMNS)
                .param(in.name())
                .param(in.description())
                .param(in.priceCents())
                .param(in.quantity())
                .query(ITEM)
                .single();
    }

    public Optional<Item> update(long id, ItemIn in) {
        return db.sql(
                        "UPDATE items SET name = ?, description = ?, price_cents = ?, quantity = ?"
                                + " WHERE id = ? RETURNING "
                                + COLUMNS)
                .param(in.name())
                .param(in.description())
                .param(in.priceCents())
                .param(in.quantity())
                .param(id)
                .query(ITEM)
                .optional();
    }

    public boolean delete(long id) {
        return db.sql("DELETE FROM items WHERE id = ?").param(id).update() == 1;
    }
}
