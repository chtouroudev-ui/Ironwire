package bench;

import com.fasterxml.jackson.annotation.JsonIgnore;
import com.fasterxml.jackson.annotation.JsonProperty;
import jakarta.validation.constraints.AssertTrue;
import jakarta.validation.constraints.Min;
import jakarta.validation.constraints.NotNull;

public record ItemIn(
        @NotNull String name,
        @NotNull String description,
        @NotNull @Min(0) @JsonProperty("price_cents") Integer priceCents,
        @NotNull @Min(0) Integer quantity) {

    /** Lengths in code points; {@code @Size} would count UTF-16 units. */
    @JsonIgnore
    @AssertTrue
    public boolean isTextValid() {
        return fits(name, 1, 200) && fits(description, 0, 2000);
    }

    private static boolean fits(String s, int min, int max) {
        if (s == null || s.indexOf('\0') >= 0) {
            return false;
        }
        int length = s.codePointCount(0, s.length());
        return length >= min && length <= max;
    }
}
