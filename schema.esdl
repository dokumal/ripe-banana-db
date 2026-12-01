mixin Timestamps {
    created_at: timestamptz = now()
    updated_at: timestamptz = now()
}

enum Role {
    User,
    Admin,
    Mod,
}

struct Address {
    city: str
    zip: str
}

type User with Timestamps {
    name: str
    email: str @unique
    age: int = 0
    role: Role = Role.User
    address: Address?
    tags: [str] = [] @index(gin)

    best_friend: User? @on_delete(set_null)
    friends: [User]
    posts: [Post] via Post.author

    is_adult => self.age >= 18

    @check(self.age >= 0)
}

type Post with Timestamps {
    title: str
    published: bool = false
    views: int = 0
    author: User @on_delete(cascade)
    keywords: [str] = [] @index(gin)
    comments: [Comment] via Comment.post

    policy read(p, ctx) => p.published || p.author.id == ctx.user_id

    @index(author, views desc) where self.published
}

type Comment with Timestamps {
    body: str
    post: Post @on_delete(cascade)
    author: User @on_delete(cascade)
    parent: Comment? @on_delete(cascade)
    replies: [Comment] via Comment.parent
}
