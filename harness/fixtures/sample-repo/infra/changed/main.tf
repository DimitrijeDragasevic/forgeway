terraform {
  backend "local" {
    path = "state/custom.tfstate"
  }
}

resource "terraform_data" "kept" {
  input = "keep-v1"
}

resource "terraform_data" "updated" {
  input = "after"
}

resource "terraform_data" "added" {
  input = "created"
}
