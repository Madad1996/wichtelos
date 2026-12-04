// This is a test file for syntax highlighting
fn main() {
    let mut x = 42;
    let name = "Hello, World!";
    
    if x > 10 {
        println!("{}", name);
    }
    
    for i in 0..10 {
        x += i;
    }
    
    struct Point {
        x: i32,
        y: i32,
    }
    
    impl Point {
        pub fn new(x: i32, y: i32) -> Self {
            Self { x, y }
        }
    }
}
