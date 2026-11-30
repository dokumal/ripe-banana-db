module default {
    type User {
        required name: str;
        required email: str {
            constraint exclusive;
        };
        age: int64 {
            default := 0;
        };
        multi tags: str;
        best_friend: User;
        multi friends: User;
    }

    type Post {
        required title: str;
        required author: User;
        multi keywords: str;
    }
}
