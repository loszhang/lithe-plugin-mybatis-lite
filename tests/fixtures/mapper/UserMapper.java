package com.example.mapper;

import java.util.List;

public interface UserMapper {
    User selectById(Long id);

    List<User> selectAll();

    int insert(User user);

    default void notMapped() {}
}
