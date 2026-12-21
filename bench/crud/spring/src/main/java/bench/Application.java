package bench;

import java.net.URI;
import java.util.Map;
import org.springframework.boot.SpringApplication;
import org.springframework.boot.autoconfigure.SpringBootApplication;

/** The CRUD service of ../SPEC.md with Spring MVC, HikariCP and JdbcClient. */
@SpringBootApplication
public class Application {
    public static void main(String[] args) {
        SpringApplication application = new SpringApplication(Application.class);
        application.setDefaultProperties(dataSource(URI.create(System.getenv("DATABASE_URL"))));
        application.run(args);
    }

    /** JDBC does not read {@code postgres://user:password@host:port/database}. */
    private static Map<String, Object> dataSource(URI url) {
        String[] user = url.getUserInfo().split(":", 2);
        return Map.of(
                "spring.datasource.url",
                "jdbc:postgresql://" + url.getHost() + ":" + url.getPort() + url.getPath(),
                "spring.datasource.username", user[0],
                "spring.datasource.password", user[1]);
    }
}
