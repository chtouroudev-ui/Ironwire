package bench;

import jakarta.validation.Valid;
import jakarta.validation.constraints.Max;
import jakarta.validation.constraints.Min;
import java.util.List;
import java.util.Map;
import org.springframework.http.HttpStatus;
import org.springframework.web.bind.annotation.DeleteMapping;
import org.springframework.web.bind.annotation.GetMapping;
import org.springframework.web.bind.annotation.PathVariable;
import org.springframework.web.bind.annotation.PostMapping;
import org.springframework.web.bind.annotation.PutMapping;
import org.springframework.web.bind.annotation.RequestBody;
import org.springframework.web.bind.annotation.RequestParam;
import org.springframework.web.bind.annotation.ResponseStatus;
import org.springframework.web.bind.annotation.RestController;

@RestController
public class ItemController {
    private static final long MAX_ID = 999_999_999_999_999L;

    private final ItemRepository items;

    public ItemController(ItemRepository items) {
        this.items = items;
    }

    @GetMapping("/health")
    public Map<String, String> health() {
        return Map.of("status", "ok");
    }

    @GetMapping("/items/{id}")
    public Item get(@PathVariable @Min(1) @Max(MAX_ID) long id) {
        return items.get(id).orElseThrow(NotFoundException::new);
    }

    @GetMapping("/items")
    public List<Item> list(
            @RequestParam(defaultValue = "20") @Min(1) @Max(100) int limit,
            @RequestParam(defaultValue = "0") @Min(0) @Max(MAX_ID) long after) {
        return items.list(after, limit);
    }

    @PostMapping("/items")
    @ResponseStatus(HttpStatus.CREATED)
    public Item create(@Valid @RequestBody ItemIn item) {
        return items.create(item);
    }

    @PutMapping("/items/{id}")
    public Item update(
            @PathVariable @Min(1) @Max(MAX_ID) long id, @Valid @RequestBody ItemIn item) {
        return items.update(id, item).orElseThrow(NotFoundException::new);
    }

    @DeleteMapping("/items/{id}")
    @ResponseStatus(HttpStatus.NO_CONTENT)
    public void delete(@PathVariable @Min(1) @Max(MAX_ID) long id) {
        if (!items.delete(id)) {
            throw new NotFoundException();
        }
    }
}
