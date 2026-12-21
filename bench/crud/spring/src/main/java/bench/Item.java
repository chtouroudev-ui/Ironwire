package bench;

import com.fasterxml.jackson.annotation.JsonProperty;

public record Item(
        long id,
        String name,
        String description,
        @JsonProperty("price_cents") int priceCents,
        int quantity) {}
