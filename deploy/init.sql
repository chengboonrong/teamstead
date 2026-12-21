\getenv app_password HR_APP_PASSWORD
CREATE ROLE hr_app LOGIN PASSWORD :'app_password';
GRANT CONNECT ON DATABASE teamstead TO hr_app;
GRANT USAGE ON SCHEMA public TO hr_app;
