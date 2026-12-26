cmake_minimum_required(VERSION 3.12)

project(rodbus_c LANGUAGES C CXX)

set(RODBUS_BACKUP_VERSION "2.0.0-M1")

# Determine the architecture
if(WIN32 AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|amd64|AMD64" AND CMAKE_SIZEOF_VOID_P EQUAL 8)
    set(RODBUS_RUST_TARGET "x86_64-pc-windows-msvc")
elseif(UNIX AND CMAKE_SYSTEM_PROCESSOR MATCHES "x86_64|amd64|AMD64")
    set(RODBUS_RUST_TARGET "x86_64-unknown-linux-gnu")
elseif(UNIX AND CMAKE_SYSTEM_PROCESSOR MATCHES "aarch64")
    set(RODBUS_RUST_TARGET "aarch64-unknown-linux-gnu")
else()
    message(FATAL_ERROR "target architecture not supported by this CMake file")
endif()

# Find the Rodbus package
if(EXISTS ${CMAKE_CURRENT_LIST_DIR}/generated)
    message("Rodbus package is local")
    # Use the locally built library
    find_package(rodbus REQUIRED HINTS ${CMAKE_CURRENT_LIST_DIR}/generated/cmake)
else()
    message("No local rodbus, fetching remote library version ${RODBUS_BACKUP_VERSION}")

    # Download the library from GitHub
    include(FetchContent)
    FetchContent_Declare(
        rodbus
        URL https://github.com/stepfunc/rodbus/releases/download/${RODBUS_BACKUP_VERSION}/rodbus-${RODBUS_BACKUP_VERSION}.zip
        DOWNLOAD_EXTRACT_TIMESTAMP TRUE
    )

    FetchContent_GetProperties(rodbus)
    if(NOT rodbus_POPULATED)
        FetchContent_Populate(rodbus)
        find_package(rodbus REQUIRED HINTS ${rodbus_SOURCE_DIR})
    endif()
endif()

# -------------- C examples -----------------

# C Client example
add_executable(client_example ./client_example.c)
target_link_libraries(client_example PRIVATE rodbus)

# C Server example
add_executable(server_example server_example.c)
target_link_libraries(server_example PRIVATE rodbus)

# -------------- C++ examples -----------------

# C++ Master example
add_executable(cpp_client_example client_example.cpp)
target_link_libraries(cpp_client_example PRIVATE rodbus_cpp)

# C++ Outstation example
add_executable(cpp_server_example server_example.cpp )
target_link_libraries(cpp_server_example PRIVATE rodbus_cpp)

# Copy the DLL after build
add_custom_command(TARGET client_example POST_BUILD 
    COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:rodbus> $<TARGET_FILE_DIR:client_example>
)
add_custom_command(TARGET server_example POST_BUILD 
    COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:rodbus> $<TARGET_FILE_DIR:server_example>
)
add_custom_command(TARGET cpp_client_example POST_BUILD 
    COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:rodbus> $<TARGET_FILE_DIR:cpp_client_example>
)
add_custom_command(TARGET cpp_server_example POST_BUILD 
    COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:rodbus> $<TARGET_FILE_DIR:cpp_server_example>
)

# -------------- tests -----------------

# run by ctest
enable_testing()

add_executable(lifecycle_test lifecycle_test.c)
target_link_libraries(lifecycle_test PRIVATE rodbus)

add_executable(cpp_lifecycle_test lifecycle_test.cpp)
target_link_libraries(cpp_lifecycle_test PRIVATE rodbus_cpp)
target_compile_definitions(cpp_lifecycle_test PRIVATE CERTS="${CMAKE_CURRENT_LIST_DIR}/../../../certs/ca_chain/")

# the C test waits with the platform's own lock and condition variable
find_package(Threads REQUIRED)
add_executable(integration_test integration_test.c)
target_link_libraries(integration_test PRIVATE rodbus Threads::Threads)

add_executable(cpp_integration_test integration_test.cpp)
target_link_libraries(cpp_integration_test PRIVATE rodbus_cpp)

foreach(test lifecycle_test cpp_lifecycle_test integration_test cpp_integration_test)
    add_test(NAME ${test} COMMAND ${test})
    set_tests_properties(${test} PROPERTIES TIMEOUT 60)
    add_custom_command(TARGET ${test} POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy_if_different $<TARGET_FILE:rodbus> $<TARGET_FILE_DIR:${test}>
    )
endforeach()
